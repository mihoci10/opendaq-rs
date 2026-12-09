// A reader's data-available callback that shares state with the main thread.
//
// openDAQ calls the callback from its own threads as packets arrive, so the
// closure has to be `Send + Sync`, and any state it shares with the rest of
// the program lives behind an `Arc`: here an atomic count of notifications
// and the set of threads the callback ran on.  A plain `&mut`, an `Rc` or a
// `RefCell` would not compile, precisely because of those threads.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use opendaq::{Instance, Procedure, StreamReader};

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");
    device.set_property_value("GlobalSampleRate", 1000)?;
    let reader = StreamReader::<f64>::new(&device.channels()?[0].signals()?[0])?;

    let notifications = Arc::new(AtomicUsize::new(0));
    let threads = Arc::new(Mutex::new(BTreeSet::new()));

    // The closure gets its own handles to the shared state, and never the
    // reader: a reader holding a callback that holds the reader is never
    // freed.
    let on_ready = Procedure::from_fn({
        let notifications = Arc::clone(&notifications);
        let threads = Arc::clone(&threads);
        move |_args| {
            notifications.fetch_add(1, Ordering::Relaxed);
            let thread = format!("{:?}", std::thread::current().id());
            threads.lock().unwrap().insert(thread);
            Ok(())
        }
    })?;
    reader.set_on_data_available(&on_ready)?;

    // Read half a second of samples while the callback counts in the
    // background.
    let mut samples = 0;
    for _ in 0..5 {
        samples += reader.read(100, 1000)?.sample_count();
    }

    println!("Read {samples} samples.");
    println!(
        "The callback fired {} time(s).",
        notifications.load(Ordering::Relaxed)
    );
    println!("Main thread:     {:?}", std::thread::current().id());
    println!("Callback ran on: {:?}", threads.lock().unwrap());
    Ok(())
}
