// Adds a statistics function block, connects a reference channel's signal to
// its input port, and reads back the averaged output signals.

use opendaq::{Instance, InstanceBuilder, MultiReader};

fn main() -> opendaq::Result<()> {
    // Instance::new() already loads the bundled modules; build from an
    // InstanceBuilder when you want to control the module search path.
    let builder = InstanceBuilder::new()?;
    // The bundled modules (reference device, function blocks, streaming):
    let bundled = opendaq::native_library_directory().expect("native libraries");
    builder.set_module_path(&bundled.to_string_lossy())?;
    // Your own modules folder:
    // builder.add_module_path("/path/to/your/modules")?;
    let instance = Instance::from_builder(&builder)?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");

    let channel = &device.channels()?[0];
    channel.set_property_value("Amplitude", 5.0)?;
    channel.set_property_value("DC", 1.0)?;

    let statistics = instance
        .add_function_block("RefFBModuleStatistics")?
        .expect("statistics function block");
    statistics.set_property_value("BlockSize", 100)?;

    let status = statistics.status_container()?.expect("status container");
    let show_status = |label: &str| -> opendaq::Result<()> {
        println!(
            "{label} {} ({})",
            status.status("ComponentStatus")?.expect("status").value()?,
            status.status_message("ComponentStatus")?
        );
        Ok(())
    };
    show_status("Before connect:")?;
    statistics.input_ports()?[0].connect(&channel.signals()?[0])?;
    show_status("After connect: ")?;

    // Find the outputs by local id, not name: a signal's name is a mutable
    // display label, while its local id is stable within its parent.
    let outputs = statistics.signals()?;
    let output = |local_id: &str| {
        outputs
            .iter()
            .find(|signal| signal.local_id().is_ok_and(|id| id == local_id))
            .cloned()
            .expect("statistics output signal")
    };
    let reader = MultiReader::<f64>::new(&[output("avg"), output("rms")])?;

    let values = reader.read(5, 1000)?;
    println!("{:>10}{:>12}", "avg", "rms");
    for (avg, rms) in values[0].iter().zip(&values[1]) {
        println!("{avg:>10.4}{rms:>12.4}");
    }
    Ok(())
}
