// Compiles the C++ adapter against an openDAQ SDK.
//
// OPENDAQ_SDK_DIR names the SDK: the directory holding include/ and lib/ of
// an official openDAQ package.  The module links against OPENDAQ_LINK_DIR when
// it is set, which names the openDAQ libraries of the installation that will
// load the module (the Python package's folder, for instance); otherwise
// against the SDK's lib/.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=OPENDAQ_SDK_DIR");
    println!("cargo:rerun-if-env-changed=OPENDAQ_LINK_DIR");
    println!("cargo:rerun-if-changed=adapter/adapter.cpp");
    println!("cargo:rerun-if-changed=adapter/adapter.h");
    println!("cargo:rerun-if-env-changed=DOCS_RS");

    // docs.rs has no openDAQ SDK, and documenting the crate needs no adapter.
    if std::env::var_os("DOCS_RS").is_some() {
        return;
    }

    let sdk = PathBuf::from(std::env::var("OPENDAQ_SDK_DIR").expect(
        "OPENDAQ_SDK_DIR must name an openDAQ SDK (the directory holding include/ and lib/)",
    ));
    let lib = std::env::var("OPENDAQ_LINK_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| sdk.join("lib"));

    let mut build = cc::Build::new();
    build.cpp(true);
    // Outside MSVC, openDAQ's factory macros rely on GNU comma elision
    // (`, ##__VA_ARGS__`), which GCC turns off in strict ISO mode. CMake builds
    // openDAQ and its modules as gnu++17 by default; do the same.
    let standard = if build.get_compiler().is_like_msvc() {
        "c++17"
    } else {
        "gnu++17"
    };
    build
        .std(standard)
        .file("adapter/adapter.cpp")
        .include(sdk.join("include"))
        // The definitions openDAQ's CMake targets give every module.
        .define("OPENDAQ_ENABLE_PARAMETER_VALIDATION", None)
        .define("OPENDAQ_THREAD_SAFE", None)
        .define("OPENDAQ_SKIP_LIB_LINK", None)
        .define("OPENDAQ_ENABLE_ACCESS_CONTROL", None)
        .define("OPENDAQ_LINKS_CORE_OBJECTS", None)
        .define("OPENDAQ_LINKS_OPENDAQ", None)
        .define("OPENDAQ_TRACK_SHARED_LIB_OBJECT_COUNT", None)
        .define("FMT_HEADER_ONLY", "1")
        // The official packages are release builds; match their headers' view.
        .define("NDEBUG", None)
        .flag_if_supported("-Wno-deprecated-declarations")
        .flag_if_supported("-Wno-unused-parameter")
        .compile("opendaq_module_adapter");

    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in ["opendaq-64-3", "daqcoreobjects-64-3", "daqcoretypes-64-3"] {
        println!("cargo:rustc-link-lib=dylib={name}");
    }

    // openDAQ's headers hash with xxHash, which the shared libraries do not
    // export: the SDK ships it as a static library that its CMake targets link
    // into every module.
    let sdk_lib = sdk.join("lib");
    if sdk_lib != lib {
        println!("cargo:rustc-link-search=native={}", sdk_lib.display());
    }
    println!("cargo:rustc-link-lib=static=xxhash");
}
