# opendaq-module

[![Crates.io](https://img.shields.io/crates/v/opendaq-module.svg)](https://crates.io/crates/opendaq-module)
[![Documentation](https://docs.rs/opendaq-module/badge.svg)](https://docs.rs/opendaq-module)
[![License](https://img.shields.io/crates/l/opendaq-module.svg)](https://github.com/mihoci10/opendaq-rs/blob/main/LICENSE)

Write [openDAQ](https://opendaq.com/) modules, with their function blocks and devices, in Rust.

A module built with this crate is an ordinary openDAQ module library. openDAQ applications load it the same way, whether they use openDAQ from C++, Python or Rust. Its function blocks and devices show up next to the ones written in C++.

## How it works

openDAQ's components are C++ objects. Their base classes provide properties, serialization, events, component status and remote access. Rather than reimplement all of that, the crate compiles a small C++ adapter against the openDAQ SDK. The adapter subclasses openDAQ's module, function block, device and channel classes and forwards their hooks to Rust through a C ABI. The Rust side talks to openDAQ through the [`opendaq`](https://crates.io/crates/opendaq) crate, loaded from the same openDAQ libraries the application already uses, so the process holds a single copy of openDAQ.

## Requirements

- An openDAQ SDK: the directory holding `include/` and `lib/` of an official openDAQ package.
- A C++17 compiler.

A module loads only into an openDAQ with the same major and minor version as the SDK it was built against. openDAQ checks this when it loads the module and refuses a mismatch.

## Writing a module

The model is the one of openDAQ's C++ modules. Implement `FunctionBlockImpl` for a function block type and `DeviceImpl` for a device type, then export them from a `cdylib` crate:

```rust
opendaq_module::module!(
    id: "DemoModule",
    name: "Demo module",
    version: (0, 1, 0),
    function_blocks: [Gain],
    devices: [DemoDevice],
);
```

- **Function blocks** declare their properties, property handlers, input ports and signals in `new`. Their hooks are named after the virtual methods of the C++ base class: `on_connected`, `on_disconnected` and `on_packet_received`. The hooks run once `new` returned, so connecting a port from `new` does not run `on_connected`. By default `on_packet_received` dequeues the packets and passes descriptor changes to `on_input_descriptors` and data to `on_data`. Override it to handle packets yourself.
- **Devices** declare their info, properties, property handlers, signals and channels in `new`. They offer themselves in discovery through `discover`. A device is reached through connection strings that start with its `CONNECTION_PREFIX`, such as `daq.rustdemo://device0`; the address after `://` becomes its local id, with `/` and `%` percent-encoded. Function blocks from any loaded module can be added to it. `acquire` runs on a thread of its own every `ACQUISITION_PERIOD`. A device can instead run threads of its own, and reach its state from them through a `Handle`.
- **Channels** are types of their own, with their own properties, handlers and state. `DeviceSetup::add_channel` returns a `ChannelHandle` the device keeps, and uses to reach the channel's state.

When `new` fails, the component is not added, and the client's error carries the message.

Property handlers are registered per property, as in C++: `on_property_value_write`, `on_property_value_read`, `on_any_property_value_write` and `on_end_update`. Each returns a `HandlerId`, which `remove_handler` takes to remove the handler.
- They can be added and removed at any time, not only in `new`: `Ctx` has the same methods as the setup, so a hook, a handler, or your own thread through `Handle::lock` can add properties and handlers, and remove them.
- A handler added to the event that is running already runs in that same write.
- A write handler gets openDAQ's event arguments. It can change the value being written with `set_value`, and returning an error refuses the write.
- The other handlers can't refuse anything, so their errors become the component's status.

```rust
setup.add_property(&Property::float("Gain", 1.0, true)?)?;
setup.on_property_value_write("Gain", |fb, args| {
    fb.gain = args.value()?.try_into()?;
    Ok(())
})?;
```

### Locking

A component's state is guarded by the component's own openDAQ lock, as a C++ component's members are. Every hook and handler runs under that lock. Each receives the component as a `Ctx`, which dereferences to the state and also acts on the component itself.

openDAQ's lock is recursive, so a C++ handler can write another property of its component, and that property's handlers run before the write returns. The same works here, checked by the compiler:
- `Ctx::set_property` lends the handler's access to the state to the handlers the write runs.
- The borrow checker keeps the outer handler off the state until the write returns.

Writes from hooks work the same way, so a block can write its own properties while processing data without the deadlock that C++'s non-recursive acquisition lock risks.

A hook that returns an error, or panics, puts the component's `ComponentStatus` into Error with the error as its message, and the next hook that succeeds clears it.

A `Handle` and a device's acquisition thread keep the component alive only while each of their calls runs. Once the component is removed, `Handle::lock` fails with `Error::Removed` and the acquisition thread stops. When the component is destroyed, its state, handlers and queued calls are dropped with it, so the state's `Drop` runs then, even when the state holds a `Handle` to itself.

## Building

A module is a `cdylib` crate that depends on this one:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
opendaq-module = "0.2"
```

Build it with `OPENDAQ_SDK_DIR` naming the SDK:

```bash
OPENDAQ_SDK_DIR=/path/to/opendaq cargo build --release
```

This crate and `opendaq` are released together, with the same version. Each minor version is made for one openDAQ minor version: 0.2.x for openDAQ 3.40.

The module links against the SDK's `lib/` by default. Set `OPENDAQ_LINK_DIR` to link against the openDAQ libraries of the application that will load the module instead, for instance the folder of the `opendaq` Python package.

openDAQ loads a module only from a file named `*.module.<ext>`. Copy or link the built library under such a name, for example `demo_module.module.dylib`, into a folder the application searches for modules.

## The demo module

[`examples/demo_module.rs`](https://github.com/mihoci10/opendaq-rs/blob/main/opendaq-module/examples/demo_module.rs) has one function block and one device:

- `RustGain` multiplies its input signal by its gain, set either as a factor (`Gain`) or in decibels (`GainDb`). Each property's write handler keeps the other in step.
- `RustDemoDevice`, at `daq.rustdemo://device0`, generates a sine wave and a square wave on its `Sine` and `Square` channels. Each channel has `Frequency` and `Amplitude` properties, and refuses a frequency at or above half the sample rate. The device's `SampleRate` applies to both channels. Lowering it lowers any channel frequency that would no longer fit.

The `opendaq` crate's [`demo_module_host`](https://github.com/mihoci10/opendaq-rs/blob/main/examples/demo_module_host.rs) example loads the module into an openDAQ instance and checks all of this:
- it adds the device and changes its properties
- it checks that a write is refused
- it adds the gain block to the device and compares the block's output with its input

```bash
OPENDAQ_SDK_DIR=/path/to/opendaq cargo build -p opendaq-module --example demo_module
OPENDAQ_RUST_NATIVE_DIR=/path/to/opendaq/lib cargo run --example demo_module_host
```

`OPENDAQ_RUST_NATIVE_DIR` makes the host use the SDK's libraries. The `opendaq` crate downloads the libraries of the official openDAQ release, so it can be left out when the SDK is that release. Commands that build the whole workspace, such as `cargo test --workspace`, build this crate too, and so need `OPENDAQ_SDK_DIR`.

## Limitations

- Tested on macOS (arm64) and Linux (x64) with openDAQ 3.40.4. The adapter has Windows code paths, but Windows has not been tested yet.
- The configuration object passed when a function block or device is created is ignored.
- A refused write reaches a client as openDAQ's own "Failed to set property value" error. The handler's message is lost on the way: openDAQ wraps it in errors of its own, and its C API, which the `opendaq` crate uses, hands out only the outermost one.
- Devices cannot have sub-devices, servers or streaming of their own.
