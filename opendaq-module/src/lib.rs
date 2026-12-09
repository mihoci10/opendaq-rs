//! Write openDAQ modules, with their function blocks and devices, in Rust.
//!
//! A small C++ adapter, compiled against the openDAQ SDK by this crate's build
//! script, subclasses openDAQ's own module, function block, device and
//! channel base classes and forwards their hooks to Rust.  A Rust block or
//! device therefore gets the same properties, serialization, events, status
//! and remote access as a C++ one, and talks to openDAQ through the
//! [`opendaq`] crate.
//!
//! The model is the one of openDAQ's C++ modules: hooks named after the C++
//! virtual methods, property handlers registered per property, and the
//! component's own openDAQ lock guarding its state.  Every hook and handler
//! receives the component as a [`Ctx`]; see there for how a handler can write
//! other properties of its component.
//!
//! Implement [`FunctionBlockImpl`] or [`DeviceImpl`], then export the module
//! from a `cdylib` crate with [`module!`].  openDAQ loads a module only from
//! a file named `*.module.<ext>`, so copy or link the built library under such
//! a name into a module search folder.

use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;

pub use opendaq;

mod component;
mod device;
#[doc(hidden)]
pub mod ffi;
mod function_block;
mod host;
mod setup;
mod shared;

#[doc(hidden)]
pub use device::__register_device;
pub use device::{DeviceImpl, DiscoveredDevice};
#[doc(hidden)]
pub use function_block::__register_function_block;
pub use function_block::FunctionBlockImpl;
pub use setup::{kind, ChannelHandle, ChannelSetup, DeviceSetup, FunctionBlockSetup, Setup};
pub use shared::{Ctx, Handle, HandlerId};

/// Errors a hook can return.
#[derive(Debug)]
pub enum Error {
    /// An openDAQ call failed.
    Daq(opendaq::Error),
    /// A handle was used after its component was removed.
    Removed,
    /// The block's or device's own logic failed.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Daq(e) => write!(f, "{e}"),
            Error::Removed => f.write_str("the component was removed"),
            Error::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Daq(e) => Some(e),
            _ => None,
        }
    }
}

impl From<opendaq::Error> for Error {
    fn from(e: opendaq::Error) -> Self {
        Error::Daq(e)
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Error::Other(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Error::Other(message.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn library_directory() -> Option<PathBuf> {
    let mut buffer = vec![0 as c_char; 4096];
    let length = unsafe { ffi::daqrs_library_directory(buffer.as_mut_ptr(), buffer.len()) };
    if length == 0 {
        return None;
    }
    let text = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Some(text.into())
}

/// A C string that lives as long as the process, for the module description.
pub(crate) fn leak_c_str(text: &str) -> *const c_char {
    Box::leak(host::lossy_c_string(text).into_boxed_c_str()).as_ptr()
}

/// Builds the module; called by the `createModule` export [`module!`] defines.
///
/// # Safety
///
/// `module` and `context` are the arguments openDAQ's module manager passed.
#[doc(hidden)]
pub unsafe fn __create_module(
    module: *mut *mut c_void,
    context: *mut c_void,
    id: &str,
    name: &str,
    version: (u32, u32, u32),
    fb_types: Vec<ffi::FbType>,
    device_types: Vec<ffi::DeviceType>,
) -> u32 {
    // The Rust side reaches openDAQ through its C library; loading it from the
    // directory of the openDAQ libraries the host already uses keeps a single
    // copy of openDAQ in the process.
    let loaded = match library_directory() {
        Some(directory) => opendaq::init_from(&directory).map_err(|e| e.to_string()),
        None => Err("cannot locate the loaded openDAQ libraries".to_string()),
    };
    if let Err(message) = loaded {
        return host::failure(&format!("{name}: {message}"));
    }

    // The module lives until the process exits and keeps pointers into its
    // description, so the description is leaked on purpose.
    let fb_types: &'static [ffi::FbType] = Box::leak(fb_types.into_boxed_slice());
    let device_types: &'static [ffi::DeviceType] = Box::leak(device_types.into_boxed_slice());
    let desc: &'static ffi::ModuleDesc = Box::leak(Box::new(ffi::ModuleDesc {
        id: leak_c_str(id),
        name: leak_c_str(name),
        version_major: version.0,
        version_minor: version.1,
        version_patch: version.2,
        fb_types: fb_types.as_ptr(),
        fb_type_count: fb_types.len(),
        device_types: device_types.as_ptr(),
        device_type_count: device_types.len(),
    }));
    ffi::daqrs_create_module(module, context, desc)
}

/// Exports the entry points openDAQ looks for in a module library.
///
/// Use it once, in a `cdylib` crate; both lists are optional.
///
/// ```ignore
/// opendaq_module::module!(
///     id: "DemoModule",
///     name: "Demo module",
///     version: (0, 1, 0),
///     function_blocks: [Gain],
///     devices: [DemoDevice],
/// );
/// ```
#[macro_export]
macro_rules! module {
    (
        id: $id:literal,
        name: $name:literal,
        version: ($major:literal, $minor:literal, $patch:literal)
        $(, function_blocks: [$($fb:ty),* $(,)?])?
        $(, devices: [$($device:ty),* $(,)?])?
        $(,)?
    ) => {
        /// # Safety
        ///
        /// Called by openDAQ's module manager.
        #[no_mangle]
        pub unsafe extern "C" fn createModule(
            module: *mut *mut ::std::ffi::c_void,
            context: *mut ::std::ffi::c_void,
        ) -> u32 {
            $crate::__create_module(
                module,
                context,
                $id,
                $name,
                ($major, $minor, $patch),
                ::std::vec![$($($crate::__register_function_block::<$fb>()),*)?],
                ::std::vec![$($($crate::__register_device::<$device>()),*)?],
            )
        }

        /// # Safety
        ///
        /// Called by openDAQ's module manager.
        #[no_mangle]
        pub unsafe extern "C" fn checkDependencies(message: *mut *mut ::std::ffi::c_void) -> u32 {
            $crate::ffi::daqrs_check_dependencies(message)
        }

        /// # Safety
        ///
        /// Called by openDAQ's module manager.
        #[no_mangle]
        pub unsafe extern "C" fn getCoreVersionMetadata(
            major: *mut u32,
            minor: *mut u32,
            patch: *mut u32,
            branch: *mut *mut ::std::ffi::c_void,
            sha: *mut *mut ::std::ffi::c_void,
            fork: *mut *mut ::std::ffi::c_void,
        ) -> u32 {
            $crate::ffi::daqrs_get_core_version_metadata(major, minor, patch, branch, sha, fork)
        }

        /// # Safety
        ///
        /// Called by openDAQ's module manager.
        #[no_mangle]
        pub unsafe extern "C" fn daqGetObjectCount(count: *mut usize) -> u32 {
            $crate::ffi::daqrs_get_object_count(count)
        }
    };
}
