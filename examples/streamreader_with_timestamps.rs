// Read samples together with their domain stamps and print each sample
// against its wall-clock time (UTC).
//
// The domain signal delivers plain integer ticks; a `TickConverter` reads the
// domain's origin and tick resolution once and turns every tick into
// nanoseconds since the Unix epoch.

use opendaq::{Instance, StreamReader, TickConverter};

/// Nanoseconds since the Unix epoch as a UTC time of day, e.g. "21:05:28.400000".
fn time_of_day(unix_nanos: i128) -> String {
    let micros = unix_nanos.div_euclid(1_000);
    let seconds = micros.div_euclid(1_000_000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}.{:06}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        micros.rem_euclid(1_000_000)
    )
}

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");
    let signal = &device.channels()?[0].signals()?[0];

    let reader = StreamReader::<f64>::new(signal)?;
    let converter = TickConverter::from_signal(signal)?;

    let (values, ticks) = reader.read_with_domain(10, 2000)?;
    println!("Read {} samples:", values.sample_count());
    for (value, tick) in values.iter().zip(&ticks) {
        println!(
            "  {} UTC  {value:.6}",
            time_of_day(converter.tick_to_unix_nanos(*tick))
        );
    }
    Ok(())
}
