// Loads the module of the `opendaq-module` crate's `demo_module` example,
// which is written in Rust, and drives its device and function block.
//
// Build the module first; it compiles against an openDAQ SDK:
//
//     OPENDAQ_SDK_DIR=/path/to/sdk cargo build -p opendaq-module --example demo_module
//     cargo run --example demo_module_host
//
// The module and this program must use the same openDAQ libraries, so point
// OPENDAQ_RUST_NATIVE_DIR at that SDK's lib/ when its version differs from the
// binaries this crate downloads.  Pass the module's path as the argument when
// it is not next to this program.

use std::path::{Path, PathBuf};
use std::time::Duration;

use opendaq::{
    Channel, Component, Instance, InstanceBuilder, Interface, MultiReader, Signal, StreamReader,
};

const CONNECTION_STRING: &str = "daq.rustdemo://device0";

/// The file cargo builds for a `cdylib` example on this platform.
fn built_module_name() -> String {
    format!(
        "{}demo_module{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// Copies the module into a folder of its own under the `*.module.<ext>` name
/// openDAQ's module manager looks for.
fn stage_module(module: &Path) -> std::io::Result<PathBuf> {
    let folder = std::env::temp_dir().join(format!("opendaq-demo-module-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let name = format!("demo_module.module{}", std::env::consts::DLL_SUFFIX);
    std::fs::copy(module, folder.join(name))?;
    Ok(folder)
}

/// The component at `path` below `parent`, such as "IO/Sine".
fn find<T: Interface>(parent: &Component, path: &str) -> opendaq::Result<T> {
    parent
        .find_component(path)?
        .unwrap_or_else(|| panic!("nothing at {path}"))
        .cast::<T>()
}

/// The smallest and largest value the signal produces over half a second.
fn value_span(reader: &StreamReader<f64>) -> opendaq::Result<(usize, f64, f64)> {
    std::thread::sleep(Duration::from_millis(500));
    let samples = reader.read(100_000, 0)?;
    let values = samples.values();
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Ok((values.len(), low, high))
}

fn discard_pending<V: opendaq::Sample>(reader: &StreamReader<V>) -> opendaq::Result<()> {
    std::thread::sleep(Duration::from_millis(300));
    while !reader.read(100_000, 0)?.is_empty() {}
    Ok(())
}

fn drain(reader: &MultiReader<f64>) -> opendaq::Result<()> {
    std::thread::sleep(Duration::from_millis(300));
    while reader.available_count()? > 0 {
        reader.read(10_000, 0)?;
    }
    Ok(())
}

/// Over about a second of data, how many output samples equal input x `factor`.
fn count_matches(reader: &MultiReader<f64>, factor: f64) -> opendaq::Result<(usize, usize)> {
    let (mut matching, mut total) = (0, 0);
    for _attempt in 0..5 {
        let values = reader.read(1000, 200)?;
        for (x, y) in values[0].iter().zip(&values[1]) {
            total += 1;
            if (y - x * factor).abs() <= 1e-9 * x.abs().max(1.0) {
                matching += 1;
            }
        }
    }
    Ok((matching, total))
}

fn status_of(component: &opendaq::Component) -> opendaq::Result<String> {
    let status = component.status_container()?.expect("status container");
    Ok(format!(
        "{} {:?}",
        status.status("ComponentStatus")?.expect("status").value()?,
        status.status_message("ComponentStatus")?
    ))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let module = match std::env::args_os().nth(1) {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?
            .parent()
            .expect("the program's folder")
            .join(built_module_name()),
    };
    if !module.is_file() {
        return Err(format!(
            "{} not found; build the demo_module example first",
            module.display()
        )
        .into());
    }
    let folder = stage_module(&module)?;
    let outcome = drive(&folder);
    // openDAQ unloads the module once the instance and every object of the
    // module are gone, all of which `drive` owned; until then Windows keeps
    // the file open, so a failure here is only worth a warning.
    if let Err(e) = std::fs::remove_dir_all(&folder) {
        eprintln!("Could not remove {}: {e}", folder.display());
    }
    outcome
}

fn drive(folder: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let builder = InstanceBuilder::new()?;
    builder.set_module_path(&folder.to_string_lossy())?;
    let instance = Instance::from_builder(&builder)?;

    let mut device_types: Vec<_> = instance.available_device_types()?.into_keys().collect();
    device_types.sort();
    let mut block_types: Vec<_> = instance
        .available_function_block_types()?
        .into_keys()
        .collect();
    block_types.sort();
    println!("Device types:         {device_types:?}");
    println!("Function block types: {block_types:?}");
    for info in instance.available_devices()? {
        println!(
            "Discovered:           {} ({})",
            info.connection_string()?,
            info.name()?
        );
    }

    let device = instance
        .add_device(CONNECTION_STRING)?
        .expect("the demo device");
    let info = device.info()?.expect("device info");
    println!(
        "\nAdded {}: {:?}, serial {:?}, status {}",
        device.global_id()?,
        info.name()?,
        info.serial_number()?,
        status_of(&device)?
    );

    let sine: Channel = find(&device, "IO/Sine")?;
    let sine_signal: Signal = find(&sine, "Sig/Sine")?;
    let reader = StreamReader::<f64>::new(&sine_signal)?;
    let (count, low, high) = value_span(&reader)?;
    println!("Sine at 1000 Hz, amplitude 1: {count} samples in 0.5 s, from {low:.3} to {high:.3}");

    sine.set_property_value("Amplitude", 3.0)?;
    discard_pending(&reader)?;
    let (count, low, high) = value_span(&reader)?;
    println!("Sine at amplitude 3:          {count} samples in 0.5 s, from {low:.3} to {high:.3}");

    // The device's SampleRate handler lowers a channel frequency that would
    // reach half the new rate, through a nested write on the channel.
    sine.set_property_value("Frequency", 80.0)?;
    device.set_property_value("SampleRate", 0)?;
    println!(
        "Sine at 80 Hz, then 100 Hz:   frequency is now {} Hz",
        sine.property_value("Frequency")?
    );
    match sine.set_property_value("Frequency", 60.0) {
        Ok(()) => println!("Frequency 60 Hz at 100 Hz:    accepted, which it should not be"),
        Err(e) => println!(
            "Frequency 60 Hz at 100 Hz:    refused ({e}); frequency stays {} Hz",
            sine.property_value("Frequency")?
        ),
    }

    device.set_property_value("SampleRate", 3)?;
    let timed = StreamReader::<f64, i64>::new(&sine_signal)?;
    discard_pending(&timed)?;
    std::thread::sleep(Duration::from_millis(500));
    let (samples, ticks) = timed.read_with_domain(100_000, 0)?;
    let step = ticks
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .unwrap_or(0);
    println!(
        "Sine at 2000 Hz:              {} samples in 0.5 s, {step} µs apart",
        samples.sample_count()
    );
    drop((reader, timed));

    let gain = device
        .add_function_block("RustGain")?
        .expect("the gain block");
    let square_signal: Signal = find(&device, "IO/Square/Sig/Square")?;
    gain.input_ports()?[0].connect(&square_signal)?;
    let output: Signal = find(&gain, "Sig/Output")?;
    let pair = MultiReader::<f64>::new(&[square_signal, output.clone()])?;
    println!(
        "\nAdded {} on Square, output {:?}",
        gain.global_id()?,
        output.descriptor()?.expect("descriptor").name()?
    );

    // Each of Gain and GainDb keeps the other in step from its write handler.
    for (property, value) in [("Gain", 2.5), ("GainDb", 20.0)] {
        gain.set_property_value(property, value)?;
        let factor = gain.property_value("Gain")?.as_f64().expect("Gain");
        let decibels = gain.property_value("GainDb")?.as_f64().expect("GainDb");
        drain(&pair)?;
        let (matching, total) = count_matches(&pair, factor)?;
        println!(
            "{property} set to {value}: Gain {factor:.4}, GainDb {decibels:.4}; {matching} of {total} output samples equal input x {factor:.4}"
        );
    }
    println!("Gain block status: {}", status_of(&gain)?);
    drop(pair);

    instance.remove_device(&device)?;
    println!(
        "\nRemoved the device; devices left: {}",
        instance.devices()?.len()
    );
    Ok(())
}
