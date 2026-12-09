// Watch changes to the component tree through the context's core event.
//
// The core event fires on every change within the tree: property values,
// components added or removed, signals connected, and more.  This example
// subscribes a closure, watches it report two property writes, then
// unsubscribes.

use opendaq::Instance;

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;
    let device = instance
        .add_device("daqref://device0")?
        .expect("reference device");
    let channel = &device.channels()?[0];
    let context = instance.context()?.expect("context");

    // The handler gets the changed component, which changes to the type
    // manager don't have, and the event's arguments.  A property change names
    // its property under "Name".  The handler may run on openDAQ's threads.
    let subscription = context.on_core_event()?.subscribe(|component, args| {
        let Some(component) = component else { return };
        let name = args.event_name().unwrap_or_default();
        let property = args.parameters().unwrap_or_default().remove("Name");
        println!(
            "  {} {name}: {}",
            component.local_id().unwrap_or_default(),
            property.map(|p| p.to_string()).unwrap_or_default()
        );
    })?;

    println!("subscribed:");
    channel.set_property_value("Frequency", 25.0)?;
    channel.set_property_value("Amplitude", 7.5)?;

    subscription.unsubscribe()?;
    println!("unsubscribed (no lines expected below):");
    channel.set_property_value("Frequency", 50.0)?;

    Ok(())
}
