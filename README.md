# openDAQ Rust bindings

[![Crates.io](https://img.shields.io/crates/v/opendaq.svg)](https://crates.io/crates/opendaq)
[![Documentation](https://docs.rs/opendaq/badge.svg)](https://docs.rs/opendaq)
[![License](https://img.shields.io/crates/l/opendaq.svg)](https://github.com/mihoci10/opendaq-rs/blob/main/LICENSE)

Safe Rust bindings for interacting with [openDAQ](https://opendaq.com/) devices. The native libraries of the official openDAQ release, for x64 and ARM Linux, x64 Windows, and x64 and ARM macOS, are downloaded automatically on first use (only for your platform, 9 to 19 MB), so the crate builds and runs without an openDAQ SDK, headers, or C toolchain.

## Quickstart

```powershell
cargo add opendaq
```

```rust
use opendaq::{Instance, StreamReader};

fn main() -> opendaq::Result<()> {
    let instance = Instance::new()?;

    println!("Available devices:");
    for info in instance.available_devices()? {
        println!(" - {}", info.connection_string()?);
    }

    let device = instance.add_device("daqref://device0")?.expect("device");
    let channel = &device.channels()?[0];
    let reader = StreamReader::<f64>::new(&channel.signals()?[0])?;

    device.set_property_value("GlobalSampleRate", 100)?;
    channel.set_property_value("Frequency", 0.5)?;

    println!("{:?}", reader.read(100, 2000)?.values());
    Ok(())
}
```

This prints 100 samples from the simulator device set to run at 100 Hz, a sine wave at 0.5 Hz.

If something fails, run a healthcheck to verify that the crate can find and load the native openDAQ libraries:

```rust
opendaq::healthcheck();
```

See the [`examples/`](./examples/) folder for the most common use cases: stream/tail/block/multi readers, building signals and sending packets by hand, property batching, events, function properties, search filters, device locking, log-file download, and stateful callbacks driven by data-ready notifications.

### Native binaries

The first use downloads the openDAQ libraries for your platform from the GitHub release pinned in `src/native_manifest.rs`, verifies their SHA-256 checksum, and caches them per user (`~/.cache/opendaq-rs/` on Linux, `~/Library/Caches/opendaq-rs/` on macOS, `%LOCALAPPDATA%\opendaq-rs\cache\` on Windows). Subsequent runs reuse the cache. The download needs `curl` and `tar`, which ship with Linux, macOS, and Windows 10+.

The loader looks for the libraries in this order:

1. the directory named by the `OPENDAQ_RUST_NATIVE_DIR` environment variable,
2. `bin/<platform>/` inside the crate source directory (a local development build),
3. the per-user download cache, downloading into it when necessary.

Set `OPENDAQ_NO_DOWNLOAD` to forbid the automatic download (e.g. in offline or CI environments); you can still trigger it explicitly with `opendaq::install_native_libraries()`. Set `OPENDAQ_NATIVE_ARCHIVE_URL` to fetch the archive from a mirror instead of GitHub (checksum verification is skipped for mirrors). Call `opendaq::init()` to surface loading problems as a `Result` instead of a panic on first use.

Each release of the crate is made for one openDAQ minor version: 0.2.x for openDAQ 3.40. The loader refuses libraries of another major or minor version, wherever they come from, because openDAQ's C functions can change between minor versions.

The downloaded libraries are those of the official openDAQ release, repacked: the core libraries, the C bindings library, and the reference device, reference function block and native streaming client modules. They need:

- **Linux** (x64, arm64): glibc 2.38 and the libstdc++ of GCC 13 or newer, as in Ubuntu 24.04, Debian 13, Fedora 39, RHEL 10 or later. The reference function block module also needs X11, libudev and FreeType (`libx11-6 libxrandr2 libxcursor1 libxi6 libudev1 libfreetype6` on Debian and Ubuntu), because openDAQ builds it with a renderer block. Without them openDAQ skips that module with a warning, and everything else works.
- **macOS**: 10.15 or later on Intel, 11 or later on Apple silicon.
- **Windows** (x64): the Microsoft Visual C++ 2015–2022 Redistributable.

On an older system, build openDAQ from source and point `OPENDAQ_RUST_NATIVE_DIR` at the built libraries. In a checkout of this repository, `make clone-opendaq build-native OPENDAQ_RUNTIME_TRIPLE=linux-arm64` builds the pinned release into `bin/linux-arm64/`; the default platform is `linux-x64`. The build needs CMake and a C++ toolchain, and leaves the renderer out of the reference function block module, so it needs no X11 libraries.

### Writing modules in Rust

The [`opendaq-module`](https://crates.io/crates/opendaq-module) crate builds openDAQ modules whose function blocks and devices are written in Rust. It is released together with this crate, with the same version. Any openDAQ application can load its modules next to modules written in C++. Building one needs an openDAQ SDK and a C++ compiler; see its [README](https://github.com/mihoci10/opendaq-rs/blob/main/opendaq-module/README.md) and the `demo_module_host` example, which loads its demo module.

## Some details

The crate is composed of two layers:

- `opendaq::sys` contains the low-level FFI surface that closely mirrors the C API: one typed `unsafe extern "C"` function pointer per C function (resolved at runtime from the loaded libraries), the enums, and the error-code constants. It is autogenerated from the C header files (in `openDAQ/bindings/c/`) and not intended for direct use.
- The crate root contains the high-level API that wraps the low level in safe, idiomatic Rust. This is the intended interface for end users.

The native libraries are loaded dynamically at runtime (COM-style flat C ABI), so no linking happens at build time; an ABI mismatch surfaces as a missing-symbol error rather than memory corruption, and symbols missing from older/newer library builds surface as `OPENDAQ_ERR_NOTIMPLEMENTED` errors only when actually called.

Every openDAQ object is a reference-counted interface. Wrappers release their reference on drop and add one on clone, so objects are never freed manually. The interface hierarchy is modeled with `Deref`: a `Channel` dereferences to `FunctionBlock`, then `Folder`, `Component`, `PropertyObject`, down to `BaseObject`, so parent-interface methods are directly available. Conversions:

- `obj.cast::<T>()` — query the object for interface `T` (a checked `queryInterface`); `try_cast::<T>()` returns an `Option` instead of an error and `is_a::<T>()` just tests.
- `obj.to_value()` — cross into Rust: a boxed scalar yields its native value, a daq list a `Vec`, a daq dict key/value pairs, recursively; an object with no Rust form stays an `Object` wrapper.
- `obj.component_kind()` — the most-derived component interface (`Channel`, `Signal`, `Device`, ...), for discovering a component's concrete type before casting.

### Boxing / unboxing

The high-level API insulates you from openDAQ's C types. Generic arguments accept plain Rust values (boxing, on input, via `impl Into<Value>`) and generic results come back as `Value` (unboxing, on output); the two directions are inverses:

| Rust value | openDAQ core type |
|------------|-------------------|
| `String` / `&str` | `String` |
| `i64` (and smaller ints) | `Int` |
| `f64` / `f32` | `Float` |
| `bool` | `Bool` |
| `Ratio` | `Ratio` |
| `Complex` | `ComplexNumber` |
| `Vec<T: Into<Value>>` | `List` |
| `Value::Dict` pairs | `Dict` |
| any interface wrapper | its object |

Typed signatures don't need `Value` at all: strings cross as `&str`/`String`, typed lists as `Vec<T>`, dicts as `HashMap`, enums as Rust enums, and nullable objects as `Option<T>`. `property_value` already applies the unboxing for you.

### Readers

Readers are generic over the sample types they decode into: `StreamReader<V = f64, D = i64>` reads values as `V` and domain stamps as `D`, so `read` returns typed data with no buffers in sight. `read` returns `Samples<V>`, which carries the per-sample width alongside the flat values: for scalar signals it behaves like a `Vec`, while dimensioned signals (e.g. FFT spectra) expose one row per sample via `.rows()`. `TailReader` and `BlockReader` follow the same pattern; a block reader's rows are whole blocks.

A read stops where the signal's descriptor changes, so that every read has a single sample width; the next read continues with the new one. A change that would end a read before its first sample is read past, so the first read of a new reader returns data. `MultiReader` reads scalar signals only, and refuses a dimensioned one.

When a signal's descriptor changes to a sample type the reader cannot convert, the reader is invalidated: `read` fails with an error whose `is_reader_invalidated()` is true, and reading is resumed by building a `from_existing` reader with matching read types.

### Callbacks

openDAQ events and callables invoke plain Rust closures:

```rust
let subscription = channel.on_property_value_write("Amplitude")?.subscribe(|_channel, args| {
    println!("Amplitude written: {:?}", args.value());
})?;
subscription.unsubscribe()?;

let sum = opendaq::FunctionObject::from_fn(|args| {
    Ok(opendaq::Value::from(args[0].as_i64().unwrap_or(0) + args[1].as_i64().unwrap_or(0)))
})?;
obj.set_property_value("Sum", &sum)?;
```

An event's handlers take its sender and arguments as the types openDAQ fires it with, as the C++ API's `Event<Sender, Args>` does. The context's core event hands over an `Option<Component>`, because changes to the type manager have no component. `subscribe` returns a `Subscription`, whose `unsubscribe` removes the closure; dropping it leaves the closure subscribed.

Closures must be `Send + Sync` (openDAQ may invoke them from its worker threads); a panic or error inside one is reported to the native caller as an openDAQ error instead of unwinding across the C boundary. Since openDAQ has no destruction hook for callables, each closure-backed procedure/function keeps its closure alive for the rest of the process. An event handler's closure is released once nothing references the handler any more, neither an event nor an `EventHandler` value.

## Development

The Makefile handles cloning the pinned openDAQ source, building the native libraries into `bin/<platform>/`, and regenerating the generated Rust bindings.

```bash
make bindings             # clone pinned openDAQ source, build native libs, regenerate bindings
make regenerate-bindings  # regenerate src/sys/generated.rs and src/generated/ from the openDAQ headers
make test                 # cargo test
make examples             # build all examples
```

Override `OPENDAQ_REF` in the Makefile for a different upstream version. The generator lives in `tools/generate_bindings.py` (with `tools/parse_bindings.py`); regenerate whenever the pinned openDAQ version changes. It reads openDAQ's generated C headers (`bindings/c/include/`) for the function signatures, and the C++ interface headers they are generated from (`core/`) for interface inheritance, list and dictionary element types, default argument values, and doc comments.

### Folder structure

- `src/` — hand-written runtime (loader, object model, values, readers, callbacks, ...)
- `src/sys/generated.rs`, `src/generated/` — autogenerated low-level and high-level bindings (committed)
- `examples/` — stand-alone example programs
- `opendaq-module/` — a separate crate for writing openDAQ modules (devices and function blocks) in Rust
- `tools/` — the binding generator, and the script that repacks the official openDAQ release's libraries
- `tests/` — integration tests
- `bin/` — locally built or downloaded native openDAQ libraries (not committed). End users instead get the release archives pinned in `src/native_manifest.rs`, which the `Native binaries` GitHub Actions workflow repacks from the official openDAQ release and publishes as release assets

## License

MIT. openDAQ itself is licensed under Apache-2.0.
