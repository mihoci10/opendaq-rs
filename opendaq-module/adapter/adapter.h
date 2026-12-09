/*
 * The C boundary between openDAQ's C++ base classes and Rust.
 *
 * A host is a component whose behaviour Rust supplies: a function block, a
 * device or one of a device's channels.  Rust builds its state when the
 * component is created, attaches it to the host, and uses the host to declare
 * signals, ports and channels, to subscribe to property events and to take
 * the component's lock.
 *
 * Every object pointer passed between the two sides is an owned reference
 * that the receiver releases.  Host handles are borrowed: the component owns
 * the Rust state, so the state must not own the component back.
 *
 * Failures travel as openDAQ error codes, with their message in openDAQ's
 * error info for the calling thread, as they do across openDAQ's own C API.
 */
#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef uint32_t daqrs_err;
typedef struct daqrs_host daqrs_host;

/* The property events a component can subscribe to. */
enum
{
    /* One property's value is about to be written; failing refuses the write. */
    DAQRS_EVENT_WRITE = 0,
    /* One property's value is being read. */
    DAQRS_EVENT_READ = 1,
    /* Any property's value is about to be written, after that property's own handlers. */
    DAQRS_EVENT_ANY_WRITE = 2,
    /* A batch of writes ended. */
    DAQRS_EVENT_END_UPDATE = 3
};

typedef struct daqrs_component_vtable
{
    /* The component is being destroyed: free the state. */
    void (*destroy)(void* state);
    /* The component was removed from its tree; it may stay alive a while. */
    void (*removed)(void* state);
    /* A subscribed property event; `args` is the event's arguments object.
     * A failure refuses a write; Rust reports only write handlers' failures. */
    daqrs_err (*on_event)(void* state, uint64_t handler, void* args);
    /* Function blocks only; null for other components.  Calls that arrive
     * before the state is attached, such as a port connected while the block
     * is created, are dropped. */
    void (*on_packet_received)(void* state, void* input_port);
    void (*on_connected)(void* state, void* input_port);
    void (*on_disconnected)(void* state, void* input_port);
} daqrs_component_vtable;

typedef void (*daqrs_add_device_info)(void* list, const char* connection_string, const char* name, const char* serial_number);

typedef struct daqrs_fb_type
{
    const char* id;
    const char* name;
    const char* description;
    /* Builds the state of a new block and attaches it to the host. */
    daqrs_err (*create)(daqrs_host* host);
} daqrs_fb_type;

typedef struct daqrs_device_type
{
    const char* id;
    const char* name;
    const char* description;
    /* Connection strings of this type read "<prefix>://<address>". */
    const char* prefix;
    /* Reports the devices of this type that can be connected now. */
    void (*discover)(void* list, daqrs_add_device_info add);
    /* Builds the state of a new device and attaches it to the host. */
    daqrs_err (*create)(daqrs_host* host, const char* connection_string);
} daqrs_device_type;

typedef struct daqrs_module_desc
{
    const char* id;
    const char* name;
    uint32_t version_major;
    uint32_t version_minor;
    uint32_t version_patch;
    const daqrs_fb_type* fb_types;
    size_t fb_type_count;
    const daqrs_device_type* device_types;
    size_t device_type_count;
} daqrs_module_desc;

/* Module entry points; the Rust module exports them under openDAQ's names. */
daqrs_err daqrs_create_module(void** module, void* context, const daqrs_module_desc* desc);
daqrs_err daqrs_check_dependencies(void** message);
daqrs_err daqrs_get_core_version_metadata(
    unsigned* major, unsigned* minor, unsigned* patch, void** branch, void** sha, void** fork);
daqrs_err daqrs_get_object_count(size_t* count);

/* Directory of the openDAQ libraries this process loaded; 0 if unknown. */
size_t daqrs_library_directory(char* buffer, size_t size);

/* Stores `message` as the calling thread's error info and returns
 * OPENDAQ_ERR_GENERALERROR, for a Rust callback that failed. */
daqrs_err daqrs_fail(const char* message);

/* Hands the host its Rust state; the host destroys it with the component. */
void daqrs_host_attach(daqrs_host* host, void* state, const daqrs_component_vtable* vtable);
/* The component itself, as a property object. */
daqrs_err daqrs_host_object(daqrs_host* host, void** object);
/* A weak reference to the component, which does not keep it alive. */
daqrs_err daqrs_host_weak_ref(daqrs_host* host, void** weak_ref);
/* An owned reference to the component behind `weak_ref`, or null once the
 * component's destruction began. */
void* daqrs_weak_ref_upgrade(void* weak_ref);
/* Takes the component's recursive lock; releasing `guard` unlocks it. */
daqrs_err daqrs_host_lock(daqrs_host* host, void** guard);
/* `property` names the property for the write and read events and is null for the others. */
daqrs_err daqrs_host_subscribe(daqrs_host* host, int event, const char* property, uint64_t handler);
daqrs_err daqrs_host_unsubscribe(daqrs_host* host, uint64_t handler);
daqrs_err daqrs_host_add_signal(daqrs_host* host, const char* local_id, void** signal);
daqrs_err daqrs_host_set_status(daqrs_host* host, int ok, const char* message);

/* These fail with OPENDAQ_ERR_NOTSUPPORTED on a host that has no such part:
 * input ports exist on function blocks, channels and device info on devices. */
daqrs_err daqrs_host_add_input_port(daqrs_host* host, const char* local_id, void** input_port);
daqrs_err daqrs_host_add_channel(daqrs_host* host, const char* local_id, daqrs_host** channel);
daqrs_err daqrs_host_set_device_info(daqrs_host* host, const char* name, const char* serial_number);

#ifdef __cplusplus
}
#endif
