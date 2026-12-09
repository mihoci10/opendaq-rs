//! Declarations matching `adapter/adapter.h`.

use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
pub struct Host {
    _private: [u8; 0],
}

pub const EVENT_WRITE: c_int = 0;
pub const EVENT_READ: c_int = 1;
pub const EVENT_ANY_WRITE: c_int = 2;
pub const EVENT_END_UPDATE: c_int = 3;

pub type Hook = unsafe extern "C" fn(*mut c_void, *mut c_void);

#[repr(C)]
pub struct ComponentVTable {
    pub destroy: unsafe extern "C" fn(*mut c_void),
    pub removed: unsafe extern "C" fn(*mut c_void),
    pub on_event: unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> u32,
    pub on_packet_received: Option<Hook>,
    pub on_connected: Option<Hook>,
    pub on_disconnected: Option<Hook>,
}

pub type AddDeviceInfo =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const c_char);

#[repr(C)]
pub struct FbType {
    pub id: *const c_char,
    pub name: *const c_char,
    pub description: *const c_char,
    pub create: unsafe extern "C" fn(*mut Host) -> u32,
}

#[repr(C)]
pub struct DeviceType {
    pub id: *const c_char,
    pub name: *const c_char,
    pub description: *const c_char,
    pub prefix: *const c_char,
    pub discover: unsafe extern "C" fn(*mut c_void, AddDeviceInfo),
    pub create: unsafe extern "C" fn(*mut Host, *const c_char) -> u32,
}

#[repr(C)]
pub struct ModuleDesc {
    pub id: *const c_char,
    pub name: *const c_char,
    pub version_major: u32,
    pub version_minor: u32,
    pub version_patch: u32,
    pub fb_types: *const FbType,
    pub fb_type_count: usize,
    pub device_types: *const DeviceType,
    pub device_type_count: usize,
}

extern "C" {
    pub fn daqrs_create_module(
        module: *mut *mut c_void,
        context: *mut c_void,
        desc: *const ModuleDesc,
    ) -> u32;
    pub fn daqrs_check_dependencies(message: *mut *mut c_void) -> u32;
    pub fn daqrs_get_core_version_metadata(
        major: *mut u32,
        minor: *mut u32,
        patch: *mut u32,
        branch: *mut *mut c_void,
        sha: *mut *mut c_void,
        fork: *mut *mut c_void,
    ) -> u32;
    pub fn daqrs_get_object_count(count: *mut usize) -> u32;
    pub fn daqrs_library_directory(buffer: *mut c_char, size: usize) -> usize;
    pub fn daqrs_fail(message: *const c_char) -> u32;

    pub fn daqrs_host_attach(host: *mut Host, state: *mut c_void, vtable: *const ComponentVTable);
    pub fn daqrs_host_object(host: *mut Host, object: *mut *mut c_void) -> u32;
    pub fn daqrs_host_weak_ref(host: *mut Host, weak_ref: *mut *mut c_void) -> u32;
    pub fn daqrs_weak_ref_upgrade(weak_ref: *mut c_void) -> *mut c_void;
    pub fn daqrs_host_lock(host: *mut Host, guard: *mut *mut c_void) -> u32;
    pub fn daqrs_host_subscribe(
        host: *mut Host,
        event: c_int,
        property: *const c_char,
        handler: u64,
    ) -> u32;
    pub fn daqrs_host_unsubscribe(host: *mut Host, handler: u64) -> u32;
    pub fn daqrs_host_add_signal(
        host: *mut Host,
        local_id: *const c_char,
        signal: *mut *mut c_void,
    ) -> u32;
    pub fn daqrs_host_set_status(host: *mut Host, ok: c_int, message: *const c_char) -> u32;
    pub fn daqrs_host_add_input_port(
        host: *mut Host,
        local_id: *const c_char,
        port: *mut *mut c_void,
    ) -> u32;
    pub fn daqrs_host_add_channel(
        host: *mut Host,
        local_id: *const c_char,
        channel: *mut *mut Host,
    ) -> u32;
    pub fn daqrs_host_set_device_info(
        host: *mut Host,
        name: *const c_char,
        serial_number: *const c_char,
    ) -> u32;
}
