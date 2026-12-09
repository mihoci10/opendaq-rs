// Generic openDAQ function block, device, channel and module classes whose
// behaviour Rust supplies.
//
// They subclass openDAQ's own base classes, so properties, serialization, core
// events, locking and status behave exactly as in a C++ module.  Rust state is
// guarded by the component's own lock, as a C++ component's members are.

#include "adapter.h"

#include <opendaq/opendaq.h>
#include <opendaq/channel_impl.h>
#include <opendaq/device_impl.h>
#include <opendaq/device_type_factory.h>
#include <opendaq/function_block_impl.h>
#include <opendaq/module_impl.h>

#include <coretypes/event_handler_impl.h>
#include <coretypes/version.h>
#include <coretypes/coretypes_config.h>
#include <coreobjects/version.h>
#include <coreobjects/coreobjects_config.h>
#include <opendaq/version.h>
#include <opendaq/opendaq_config.h>
#include <opendaq/module_check_dependencies.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif

#include <atomic>
#include <cstring>
#include <filesystem>
#include <functional>
#include <mutex>
#include <string>
#include <unordered_map>

std::atomic<std::size_t> daq::daqSharedLibObjectCount(0);

using namespace daq;

namespace
{

template <typename Sender, typename Args, typename F>
EventHandlerPtr<Sender, Args> makeHandler(F&& function)
{
    using Impl = EventHandlerImpl<Sender, Args>;
    EventHandlerPtr<Sender, Args> handler;
    checkErrorInfo(createObjectForwarding<IEventHandler, Impl>(&handler, typename Impl::Subscription(std::forward<F>(function))));
    return handler;
}

// The part of a component that Rust drives, behind one opaque handle.
class RustHost
{
public:
    virtual ~RustHost() = default;

    virtual PropertyObjectPtr hostObject() = 0;
    virtual LockGuardPtr hostLock() = 0;
    virtual SignalConfigPtr hostAddSignal(const std::string& localId) = 0;
    virtual void hostSetStatus(bool ok, const char* message) = 0;

    void attach(void* newState, const daqrs_component_vtable* newVtable)
    {
        vtable = newVtable;
        state.store(newState, std::memory_order_release);
    }

    void subscribe(int event, const char* property, uint64_t handler)
    {
        const PropertyObjectPtr object = hostObject();
        std::function<void()> unsubscribe;
        switch (event)
        {
            case DAQRS_EVENT_WRITE:
                unsubscribe = listen<PropertyValueEventArgsPtr>(
                    handler, [&](auto source) { return object->getOnPropertyValueWrite(String(property), source); });
                break;
            case DAQRS_EVENT_READ:
                unsubscribe = listen<PropertyValueEventArgsPtr>(
                    handler, [&](auto source) { return object->getOnPropertyValueRead(String(property), source); });
                break;
            case DAQRS_EVENT_ANY_WRITE:
                unsubscribe = listen<PropertyValueEventArgsPtr>(
                    handler, [&](auto source) { return object->getOnAnyPropertyValueWrite(source); });
                break;
            case DAQRS_EVENT_END_UPDATE:
                unsubscribe = listen<EndUpdateEventArgsPtr>(handler, [&](auto source) { return object->getOnEndUpdate(source); });
                break;
            default:
                DAQ_THROW_EXCEPTION(InvalidParameterException, "Unknown property event {}", event);
        }
        std::scoped_lock lock(subscriptionsMutex);
        unsubscribers[handler] = std::move(unsubscribe);
    }

    void unsubscribe(uint64_t handler)
    {
        std::function<void()> unsubscribe;
        {
            std::scoped_lock lock(subscriptionsMutex);
            const auto found = unsubscribers.find(handler);
            if (found == unsubscribers.end())
                return;
            unsubscribe = std::move(found->second);
            unsubscribers.erase(found);
        }
        unsubscribe();
    }

    daqrs_host* handle()
    {
        return reinterpret_cast<daqrs_host*>(this);
    }

    static RustHost* from(daqrs_host* host)
    {
        return reinterpret_cast<RustHost*>(host);
    }

protected:
    void* currentState() const
    {
        return state.load(std::memory_order_acquire);
    }

    void notifyRemoved()
    {
        if (void* current = currentState())
            vtable->removed(current);
    }

    void destroyState()
    {
        if (void* current = state.exchange(nullptr, std::memory_order_acq_rel))
            vtable->destroy(current);
    }

    const daqrs_component_vtable* vtable = nullptr;

private:
    // Subscribes `handler` to the event `getEvent` fetches; returns the call
    // that unsubscribes it.
    template <typename Args, typename GetEvent>
    std::function<void()> listen(uint64_t handler, GetEvent&& getEvent)
    {
        EventPtr<PropertyObjectPtr, Args> source;
        checkErrorInfo(getEvent(&source));
        auto listener = makeHandler<PropertyObjectPtr, Args>([this, handler](PropertyObjectPtr&, Args& args) { dispatch(handler, args); });
        source.addHandler(listener);
        return [source, listener] { source.removeHandler(listener); };
    }

    // Rust fails only for the handlers that can refuse: a property's own
    // write handlers, where openDAQ turns the exception into a refused write.
    void dispatch(uint64_t handler, const BaseObjectPtr& args)
    {
        if (void* current = currentState())
            checkErrorInfo(vtable->on_event(current, handler, args.addRefAndReturn()));
    }

    std::atomic<void*> state{nullptr};
    std::mutex subscriptionsMutex;
    std::unordered_map<uint64_t, std::function<void()>> unsubscribers;
};

// What every Rust-backed component shares, whatever openDAQ base it extends.
template <typename Base>
class RustComponent : public Base, public RustHost
{
public:
    template <typename... Args>
    explicit RustComponent(Args&&... args)
        : Base(std::forward<Args>(args)...)
    {
        this->initComponentStatus();
    }

    ~RustComponent() override
    {
        destroyState();
    }

    PropertyObjectPtr hostObject() override
    {
        return this->objPtr;
    }

    LockGuardPtr hostLock() override
    {
        return this->getRecursiveConfigLock2();
    }

    SignalConfigPtr hostAddSignal(const std::string& localId) override
    {
        return this->createAndAddSignal(localId);
    }

    void hostSetStatus(bool ok, const char* message) override
    {
        this->setComponentStatusWithMessage(ok ? ComponentStatus::Ok : ComponentStatus::Error, message ? message : "");
    }

protected:
    void removed() override
    {
        notifyRemoved();
        Base::removed();
    }
};

class RustFunctionBlock final : public RustComponent<FunctionBlock>
{
public:
    using RustComponent::RustComponent;

    InputPortConfigPtr addInputPort(const std::string& localId)
    {
        return createAndAddInputPort(localId, PacketReadyNotification::Scheduler);
    }

    void onConnected(const InputPortPtr& port) override
    {
        forward(&daqrs_component_vtable::on_connected, port);
    }

    void onDisconnected(const InputPortPtr& port) override
    {
        forward(&daqrs_component_vtable::on_disconnected, port);
    }

    void onPacketReceived(const InputPortPtr& port) override
    {
        forward(&daqrs_component_vtable::on_packet_received, port);
    }

private:
    using Hook = void (*daqrs_component_vtable::*)(void*, void*);

    // Ports can connect while Rust still builds the state, before the vtable
    // is attached; such calls are dropped.
    void forward(Hook hook, const InputPortPtr& port)
    {
        void* current = currentState();
        if (!current)
            return;
        if (const auto call = vtable->*hook)
            call(current, port.addRefAndReturn());
    }
};

class RustChannel final : public RustComponent<Channel>
{
public:
    RustChannel(const ContextPtr& context, const ComponentPtr& parent, const StringPtr& localId)
        : RustComponent(FunctionBlockType("RustChannel", "Channel", "A channel of a device implemented in Rust"), context, parent, localId)
    {
    }
};

FunctionBlockTypePtr fbTypeOf(const daqrs_fb_type& type)
{
    return FunctionBlockType(type.id, type.name, type.description);
}

DeviceTypePtr deviceTypeOf(const daqrs_device_type& type)
{
    return DeviceType(type.id, type.name, type.description, type.prefix);
}

DeviceInfoConfigPtr deviceInfoFor(const daqrs_device_type& type, const StringPtr& connectionString, const char* name, const char* serialNumber)
{
    auto info = DeviceInfo(connectionString, name ? name : "");
    info.setDeviceType(deviceTypeOf(type));
    if (serialNumber && *serialNumber)
        info.setSerialNumber(serialNumber);
    return info;
}

class RustDevice final : public RustComponent<Device>
{
public:
    RustDevice(const daqrs_device_type* rustType,
               const ContextPtr& context,
               const ComponentPtr& parent,
               const StringPtr& localId,
               const StringPtr& connectionString)
        : RustComponent(context, parent, localId, nullptr, localId)
        , rustType(rustType)
        , connectionString(connectionString)
    {
        setInfo(localId.getCharPtr(), nullptr);
    }

    RustHost* addChannel(const std::string& localId)
    {
        const auto channel = createAndAddChannel<RustChannel>(ioFolder, localId);
        return dynamic_cast<RustChannel*>(channel.getObject());
    }

    void setInfo(const char* name, const char* serialNumber)
    {
        deviceInfo = deviceInfoFor(*rustType, connectionString, name, serialNumber);
        this->name = name;
    }

protected:
    bool allowAddFunctionBlocksFromModules() override
    {
        return true;
    }

private:
    const daqrs_device_type* rustType;
    StringPtr connectionString;
};

// The device's local id: the connection string's address, e.g. "device0".
// A local id cannot hold '/', so it is percent-encoded, and so is the '%'
// that escapes it, which keeps different addresses on different ids.
StringPtr localIdFor(const std::string& address)
{
    if (address.empty())
        DAQ_THROW_EXCEPTION(InvalidParameterException, "The connection string has no address after \"://\"");
    std::string id;
    for (const char c : address)
    {
        if (c == '/')
            id += "%2F";
        else if (c == '%')
            id += "%25";
        else
            id.push_back(c);
    }
    return id;
}

struct DiscoverySink
{
    ListPtr<IDeviceInfo> list;
    const daqrs_device_type* type;
};

void addDiscovered(void* sink, const char* connectionString, const char* name, const char* serialNumber)
{
    // Called from Rust: nothing may unwind out of here.
    try
    {
        auto* discovered = static_cast<DiscoverySink*>(sink);
        discovered->list.pushBack(deviceInfoFor(*discovered->type, connectionString, name, serialNumber));
    }
    catch (...)
    {
    }
}

class RustModule final : public Module
{
public:
    RustModule(const ContextPtr& context, const daqrs_module_desc* desc)
        : Module(desc->name, VersionInfo(desc->version_major, desc->version_minor, desc->version_patch), context, desc->id)
        , desc(desc)
    {
    }

    DictPtr<IString, IFunctionBlockType> onGetAvailableFunctionBlockTypes() override
    {
        auto types = Dict<IString, IFunctionBlockType>();
        for (std::size_t i = 0; i < desc->fb_type_count; ++i)
            types.set(desc->fb_types[i].id, fbTypeOf(desc->fb_types[i]));
        return types;
    }

    FunctionBlockPtr onCreateFunctionBlock(const StringPtr& id,
                                           const ComponentPtr& parent,
                                           const StringPtr& localId,
                                           const PropertyObjectPtr& /*config*/) override
    {
        for (std::size_t i = 0; i < desc->fb_type_count; ++i)
        {
            const auto& type = desc->fb_types[i];
            if (id.toStdString() != type.id)
                continue;
            auto fb = createWithImplementation<IFunctionBlock, RustFunctionBlock>(fbTypeOf(type), context, parent, localId);
            // Rust starts only once the block holds a reference, so it may add
            // and release references to it without destroying it.
            checkErrorInfo(type.create(dynamic_cast<RustFunctionBlock*>(fb.getObject())->handle()));
            return fb;
        }
        DAQ_THROW_EXCEPTION(NotFoundException, "Function block type \"{}\" not found", id);
    }

    DictPtr<IString, IDeviceType> onGetAvailableDeviceTypes() override
    {
        auto types = Dict<IString, IDeviceType>();
        for (std::size_t i = 0; i < desc->device_type_count; ++i)
            types.set(desc->device_types[i].id, deviceTypeOf(desc->device_types[i]));
        return types;
    }

    ListPtr<IDeviceInfo> onGetAvailableDevices() override
    {
        auto list = List<IDeviceInfo>();
        for (std::size_t i = 0; i < desc->device_type_count; ++i)
        {
            DiscoverySink sink{list, &desc->device_types[i]};
            desc->device_types[i].discover(&sink, &addDiscovered);
        }
        return list;
    }

    DevicePtr onCreateDevice(const StringPtr& connectionString,
                             const ComponentPtr& parent,
                             const PropertyObjectPtr& /*config*/) override
    {
        const std::string address = connectionString.toStdString();
        const auto separator = address.find("://");
        if (separator == std::string::npos)
            DAQ_THROW_EXCEPTION(InvalidParameterException, "Connection string \"{}\" has no \"://\"", connectionString);
        const std::string prefix = address.substr(0, separator);
        for (std::size_t i = 0; i < desc->device_type_count; ++i)
        {
            const auto& type = desc->device_types[i];
            if (prefix != type.prefix)
                continue;
            const auto localId = localIdFor(address.substr(separator + 3));
            auto device = createWithImplementation<IDevice, RustDevice>(&type, context, parent, localId, connectionString);
            checkErrorInfo(type.create(dynamic_cast<RustDevice*>(device.getObject())->handle(), connectionString.getCharPtr()));
            return device;
        }
        DAQ_THROW_EXCEPTION(NotFoundException, "No device type accepts \"{}\"", connectionString);
    }

private:
    const daqrs_module_desc* desc;
};

// The host as the kind of component that has the part a call needs.
template <typename Component>
Component& hostAs(daqrs_host* host, const char* part)
{
    auto* component = dynamic_cast<Component*>(RustHost::from(host));
    if (!component)
        DAQ_THROW_EXCEPTION(NotSupportedException, "{} are not supported on this component", part);
    return *component;
}

}  // namespace

extern "C" daqrs_err daqrs_create_module(void** module, void* context, const daqrs_module_desc* desc)
{
    return createObject<IModule, RustModule>(reinterpret_cast<IModule**>(module), static_cast<IContext*>(context), desc);
}

extern "C" daqrs_err daqrs_check_dependencies(void** message)
{
    auto** errMsg = reinterpret_cast<IString**>(message);
    const LibraryVersion coreTypes{OPENDAQ_CORETYPES_MAJOR_VERSION, OPENDAQ_CORETYPES_MINOR_VERSION, OPENDAQ_CORETYPES_PATCH_VERSION};
    const LibraryVersion coreObjects{OPENDAQ_COREOBJECTS_MAJOR_VERSION, OPENDAQ_COREOBJECTS_MINOR_VERSION, OPENDAQ_COREOBJECTS_PATCH_VERSION};
    const LibraryVersion openDaq{OPENDAQ_OPENDAQ_MAJOR_VERSION, OPENDAQ_OPENDAQ_MINOR_VERSION, OPENDAQ_OPENDAQ_PATCH_VERSION};
    if (!isCompatibleVersion("CoreTypes", daqCoreTypesGetVersion, coreTypes, errMsg) ||
        !isCompatibleVersion("CoreObjects", daqCoreObjectsGetVersion, coreObjects, errMsg) ||
        !isCompatibleVersion("OpenDaq", daqOpenDaqGetVersion, openDaq, errMsg))
        return DAQ_MAKE_ERROR_INFO(OPENDAQ_ERR_MODULE_INCOMPATIBLE_DEPENDENCIES);
    return OPENDAQ_SUCCESS;
}

extern "C" daqrs_err daqrs_get_core_version_metadata(
    unsigned* major, unsigned* minor, unsigned* patch, void** branch, void** sha, void** /*fork*/)
{
    if (major)
        *major = OPENDAQ_OPENDAQ_MAJOR_VERSION;
    if (minor)
        *minor = OPENDAQ_OPENDAQ_MINOR_VERSION;
    if (patch)
        *patch = OPENDAQ_OPENDAQ_PATCH_VERSION;
    if (branch)
        *branch = String(OPENDAQ_OPENDAQ_BRANCH_NAME).detach();
    if (sha)
        *sha = String(OPENDAQ_OPENDAQ_REVISION_HASH).detach();
    return OPENDAQ_SUCCESS;
}

extern "C" daqrs_err daqrs_get_object_count(size_t* count)
{
    *count = daqSharedLibObjectCount;
    return OPENDAQ_SUCCESS;
}

extern "C" size_t daqrs_library_directory(char* buffer, size_t size)
{
    std::string directory;
#ifdef _WIN32
    HMODULE library = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                            reinterpret_cast<LPCWSTR>(&daqOpenDaqGetVersion),
                            &library))
        return 0;
    std::wstring path(MAX_PATH, L'\0');
    const DWORD length = GetModuleFileNameW(library, path.data(), static_cast<DWORD>(path.size()));
    if (length == 0 || length == path.size())
        return 0;
    path.resize(length);
    directory = std::filesystem::path(path).parent_path().u8string();
#else
    Dl_info info{};
    if (dladdr(reinterpret_cast<void*>(&daqOpenDaqGetVersion), &info) == 0 || !info.dli_fname)
        return 0;
    directory = std::filesystem::path(info.dli_fname).parent_path().string();
#endif
    if (directory.size() + 1 > size)
        return 0;
    std::memcpy(buffer, directory.c_str(), directory.size() + 1);
    return directory.size();
}

extern "C" daqrs_err daqrs_fail(const char* message)
{
    return DAQ_MAKE_ERROR_INFO(OPENDAQ_ERR_GENERALERROR, std::string(message ? message : ""));
}

extern "C" void daqrs_host_attach(daqrs_host* host, void* state, const daqrs_component_vtable* vtable)
{
    RustHost::from(host)->attach(state, vtable);
}

extern "C" daqrs_err daqrs_host_object(daqrs_host* host, void** object)
{
    return daqTry([&] { *object = RustHost::from(host)->hostObject().addRefAndReturn(); });
}

extern "C" daqrs_err daqrs_host_weak_ref(daqrs_host* host, void** weakRef)
{
    return daqTry([&] { *weakRef = WeakRefPtr<IPropertyObject>(RustHost::from(host)->hostObject()).detach(); });
}

extern "C" void* daqrs_weak_ref_upgrade(void* weakRef)
{
    IBaseObject* object = nullptr;
    if (OPENDAQ_FAILED(static_cast<IWeakRef*>(weakRef)->getRef(&object)))
    {
        // A component whose destruction began is not an error to the caller.
        daqClearErrorInfo();
        return nullptr;
    }
    return object;
}

extern "C" daqrs_err daqrs_host_lock(daqrs_host* host, void** guard)
{
    return daqTry([&] { *guard = RustHost::from(host)->hostLock().detach(); });
}

extern "C" daqrs_err daqrs_host_subscribe(daqrs_host* host, int event, const char* property, uint64_t handler)
{
    return daqTry([&] { RustHost::from(host)->subscribe(event, property, handler); });
}

extern "C" daqrs_err daqrs_host_unsubscribe(daqrs_host* host, uint64_t handler)
{
    return daqTry([&] { RustHost::from(host)->unsubscribe(handler); });
}

extern "C" daqrs_err daqrs_host_add_signal(daqrs_host* host, const char* localId, void** signal)
{
    return daqTry([&] { *signal = RustHost::from(host)->hostAddSignal(localId).detach(); });
}

extern "C" daqrs_err daqrs_host_set_status(daqrs_host* host, int ok, const char* message)
{
    return daqTry([&] { RustHost::from(host)->hostSetStatus(ok != 0, message); });
}

extern "C" daqrs_err daqrs_host_add_input_port(daqrs_host* host, const char* localId, void** inputPort)
{
    return daqTry([&] { *inputPort = hostAs<RustFunctionBlock>(host, "Input ports").addInputPort(localId).detach(); });
}

extern "C" daqrs_err daqrs_host_add_channel(daqrs_host* host, const char* localId, daqrs_host** channel)
{
    return daqTry([&] { *channel = hostAs<RustDevice>(host, "Channels").addChannel(localId)->handle(); });
}

extern "C" daqrs_err daqrs_host_set_device_info(daqrs_host* host, const char* name, const char* serialNumber)
{
    return daqTry([&] { hostAs<RustDevice>(host, "Device info").setInfo(name, serialNumber); });
}
