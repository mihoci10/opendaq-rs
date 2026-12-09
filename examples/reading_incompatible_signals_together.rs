// Read two linear-domain signals and one explicit-domain signal at the same
// time, and line all three up on a shared wall-clock time axis.
//
//   * The two linear signals are the reference device's analog channels.
//     Their domain is an implicit linear rule (tick = start + n*delta), and we
//     read them together with a `MultiReader`, which hands back one common
//     domain.
//
//   * The explicit-domain signal is the block average of channel 0 produced
//     by a Statistics function block with DomainSignalType = Explicit:
//     instead of a linear rule it emits, per average, the actual tick of the
//     first raw sample in its block.  We read it with a `StreamReader`.
//
// All three ride the same device clock, so every average's explicit tick
// equals one of the channel ticks -- convert both to timestamps and the
// columns line up exactly, one average every BLOCK_SIZE channel samples.

use std::collections::HashMap;

use opendaq::{Instance, MultiReader, StreamReader, TickConverter};

const SAMPLE_RATE: f64 = 100.0; // Hz, device-wide
const BLOCK_SIZE: i64 = 10; // channel samples per average
const WINDOW: usize = 30; // channel samples to display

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
    device.set_property_value("GlobalSampleRate", SAMPLE_RATE)?;

    let channels = device.channels()?;
    channels[0].set_property_value("Frequency", 5.0)?;
    channels[1].set_property_value("Frequency", 10.0)?;
    let ch0_signal = channels[0].signals()?[0].clone();
    let ch1_signal = channels[1].signals()?[0].clone();

    // Statistics block averaging channel 0 in blocks of BLOCK_SIZE samples.
    // DomainSignalType = 1 (Explicit) makes its output domain an explicit list
    // of ticks -- one tick per average, taken from the block's first raw sample.
    let stats_fb = instance
        .add_function_block("RefFBModuleStatistics")?
        .expect("statistics function block");
    stats_fb.set_property_value("BlockSize", BLOCK_SIZE)?;
    stats_fb.set_property_value("DomainSignalType", 1)?;
    stats_fb.input_ports()?[0].connect(&ch0_signal)?;
    let avg_signal = stats_fb.signals()?[0].clone();

    let multi_reader = MultiReader::<f64, i64>::new(&[ch0_signal, ch1_signal])?;
    let stream_reader = StreamReader::<f64, i64>::new(&avg_signal)?;

    // Read the window of channel samples, then the averages up to its end: an
    // average only arrives once its whole block of channel samples has.
    let (values, domain) = multi_reader.read_with_domain(WINDOW, 2000)?;
    let ticks = &domain[0];
    let last_tick = *ticks.last().expect("channel samples");
    let mut averages = HashMap::new();
    for _ in 0..50 {
        let (block_averages, average_ticks) = stream_reader.read_with_domain(100, 100)?;
        averages.extend(average_ticks.into_iter().zip(block_averages));
        if averages.keys().any(|&tick| tick >= last_tick) {
            break;
        }
    }

    // The multi reader knows its common domain once it has read.
    let channel_time = TickConverter::from_multi_reader(&multi_reader)?;
    println!(
        "{:<20}{:>14}{:>14}{:>16}",
        "time (UTC)", "channel 0", "channel 1", "avg(channel 0)"
    );
    for (row, tick) in ticks.iter().enumerate() {
        let average = averages
            .get(tick)
            .map(|average| format!("{average:.4}"))
            .unwrap_or_default();
        println!(
            "{:<20}{:>14.4}{:>14.4}{average:>16}",
            time_of_day(channel_time.tick_to_unix_nanos(*tick)),
            values[0][row],
            values[1][row]
        );
    }
    Ok(())
}
