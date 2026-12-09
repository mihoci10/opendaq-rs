// Read samples from a reference-device channel with a stream reader.
//
// The reader keeps an internal position, so consecutive reads return
// consecutive stretches of the signal.

use opendaq::{Instance, StreamReader};

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");
    let signal = &device.channels()?[0].signals()?[0];

    let reader = StreamReader::<f64>::new(signal)?;
    println!("some samples: {:?}", reader.read(100, 1000)?.values());
    println!("and more samples: {:?}", reader.read(100, 1000)?.values());
    println!("and more still: {:?}", reader.read(100, 1000)?.values());
    Ok(())
}
