// A reader is invalidated when its signal's descriptor changes to a sample
// type the reader cannot convert to its configured read type.  The reader
// needs to be recovered by creating a new one via `StreamReader::from_existing`.

use opendaq::{Instance, Sample, StreamReader};

/// Read four averages with their domain values and print them.
fn show_averages<D: Sample + std::fmt::Display>(
    reader: &StreamReader<f64, D>,
) -> opendaq::Result<()> {
    let (averages, ticks) = reader.read_with_domain(4, 1000)?;
    for (average, tick) in averages.iter().zip(&ticks) {
        println!("  tick {tick}  ->  avg {average:.3}");
    }
    Ok(())
}

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");
    let channel = &device.channels()?[0];
    channel.set_property_value("Waveform", 0)?;
    channel.set_property_value("Amplitude", 0.0)?;
    channel.set_property_value("DC", 2.0)?;
    channel.set_property_value("NoiseAmplitude", 0.0)?;

    // Average the channel in blocks of 10 samples.  DomainSignalType starts at
    // 0 = Implicit: the output domain is int64 ticks under a linear rule.
    let statistics_fb = instance
        .add_function_block("RefFBModuleStatistics")?
        .expect("statistics function block");
    statistics_fb.input_ports()?[0].connect(&channel.signals()?[0])?;
    let avg_signal = statistics_fb.signals()?[0].clone();

    // Phase 1: read averages with the domain ticks as doubles -- fine while
    // the domain is int64, which converts to float64.
    let reader = StreamReader::<f64, f64>::new(&avg_signal)?;
    println!("implicit int64 domain, read as float64:");
    show_averages(&reader)?;

    // Phase 2: switch the output domain to 2 = ExplicitRange -- each average's
    // domain value becomes the RangeInt64 tick range of the block it covers,
    // and RangeInt64 has no conversion to float64.  The change reaches the
    // reader as a descriptor-changed event in its packet queue: reads hand
    // over the samples queued before the change, then fail at the event with
    // a reader-invalidated error.
    statistics_fb.set_property_value("DomainSignalType", 2)?;
    let error = (0..50)
        .find_map(|_| reader.read_with_domain(100, 200).err())
        .expect("the domain change invalidates the reader");
    if !error.is_reader_invalidated() {
        return Err(error);
    }
    println!("{error}");

    // Recover: a new reader with read types matching the new descriptor,
    // inheriting the invalidated reader's connection and unread packets.
    let recovered = StreamReader::<f64, i64>::from_existing(&reader)?;
    println!("explicit RangeInt64 domain, read as int64 range starts:");
    show_averages(&recovered)?;
    Ok(())
}
