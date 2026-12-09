# Changelog

The `opendaq` and `opendaq-module` crates are released together, with the same version.

## 0.2.1

### Added

- `opendaq-module` is published on crates.io, for writing openDAQ modules with function blocks and devices in Rust.

## 0.2.0

Made for openDAQ 3.40. The bindings are generated from the upstream openDAQ release v3.40.4 instead of a development branch of a fork, and the downloaded libraries are that release's own, repacked.

### Breaking changes

- The crate needs Rust 1.88 or newer, up from 1.77, for `libloading` 0.9 and `sha2` 0.11.
- The loader refuses openDAQ libraries of another major or minor version than the bindings were generated for, with the new `LoadError::VersionMismatch`. This also applies to libraries named by `OPENDAQ_RUST_NATIVE_DIR`.
- `ComponentPrivate::set_parent_active` takes an `on_update` argument, as openDAQ 3.40 does.
- The downloaded Linux libraries need glibc 2.38 and the libstdc++ of GCC 13, as in Ubuntu 24.04 and Debian 13; on Ubuntu 22.04 or Debian 12, build openDAQ from source and point `OPENDAQ_RUST_NATIVE_DIR` at it. The reference function block module also needs X11, libudev and FreeType, and openDAQ skips it without them.
- Readers stop at a descriptor change, so that every read has a single sample width. `StreamReaderOptions::skip_events` is gone, and `TailReader` and `BlockReader` no longer skip descriptor changes either. `read` still re-reads past a change that ends a read before its first sample.
- A `BlockReader` row is a whole block: `block_size` samples, each of the signal's sample width.
- `MultiReader` refuses dimensioned signals. Once a descriptor change makes one of its signals dimensioned, every read fails.
- The getters of openDAQ's events, such as `on_core_event` and `on_property_value_write`, return a `TypedEvent` instead of an `Option<Event>`. Its handlers take the sender and arguments as the types openDAQ fires the event with, so they no longer cast. The context's core event hands over an `Option<Component>`, because changes to the type manager have no component.
- `subscribe` returns a `Subscription` instead of an `EventHandler`. Its `unsubscribe` removes the closure; dropping it leaves the closure subscribed.
- `Event::unsubscribe` no longer frees the handler's closure at once. The closure is freed when nothing references the handler any more.

### Added

- `opendaq::sys::check`, which turns the status of a raw `sys` call into a `Result` carrying openDAQ's message.
- `opendaq::sys::OPENDAQ_VERSION`, the openDAQ version the bindings describe.
- Downloaded libraries for Linux arm64 and macOS x64.
- openDAQ 3.40's additions: `UpdateParameters::remove_unused_devices` and `set_remove_unused_devices`, and `DiscoveryServer::mdns_with_options`.
- Names for the error codes openDAQ's C headers leave out, such as `OPENDAQ_ERR_CYCLIC_REFERENCE`.
- The generated documentation keeps openDAQ's paragraphs, section headings and in-out parameters.
- The `opendaq-module` crate, for writing openDAQ modules with function blocks and devices in Rust, and the `demo_module_host` example that loads its demo module. It is not published to crates.io yet.
- Simpler examples: they find channels through the device, and read without retry loops or sleeps.

### Fixed

- Reading a dimensioned signal, such as an FFT spectrum, with a `BlockReader`, `TailReader` or `MultiReader` could write past the end of the read buffer. So could a `StreamReader` with `skip_events` across a change of the sample width.
- After a handler was unsubscribed from one event, the next closure-backed handler could take over its callback slot, so another event still holding the first handler ran the wrong closure.
- An error could carry the message of an earlier, unrelated failure on the same thread.
- The first `MultiReader` read returned no samples: it stopped at the signals' initial descriptors. It now reads past them, as the other readers do.

### Known issues

- On macOS, openDAQ 3.40.4 aborts when an instance is built with `InstanceBuilder::enable_standard_providers(true)`: its search for the executable's folder writes past a buffer. This is an openDAQ bug.
