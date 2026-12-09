// Read two channels at once with a multi reader, which aligns the signals on
// a common clock so each row of values shares one timestamp.

use opendaq::{Instance, MultiReader, TickConverter};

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
    let channels = device.channels()?;
    channels[0].set_property_value("Frequency", 0.5)?;
    channels[1].set_property_value("Frequency", 2.0)?;

    let signals = [
        channels[0].signals()?[0].clone(),
        channels[1].signals()?[0].clone(),
    ];
    let reader = MultiReader::<f64>::new(&signals)?;
    let (values, domain) = reader.read_with_domain(8, 1000)?;

    // The common domain is known once the reader has synchronised the
    // signals, which its first read does.
    let converter = TickConverter::from_multi_reader(&reader)?;
    println!("{:<20}{:>14}{:>14}", "time (UTC)", "signal 0", "signal 1");
    for (row, tick) in domain[0].iter().enumerate() {
        println!(
            "{:<20}{:>14.6}{:>14.6}",
            time_of_day(converter.tick_to_unix_nanos(*tick)),
            values[0][row],
            values[1][row]
        );
    }
    Ok(())
}
