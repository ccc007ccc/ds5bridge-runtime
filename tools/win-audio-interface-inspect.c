#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define COBJMACROS

#include <windows.h>
#include <initguid.h>
#include <setupapi.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <functiondiscoverykeys_devpkey.h>
#include <propidl.h>

#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

#ifndef SPDRP_BASE_CONTAINERID
#define SPDRP_BASE_CONTAINERID 0x00000024
#endif

static const GUID devinterface_audio_render = {
    0xe6327cad, 0xdcec, 0x4949,
    {0xae, 0x8a, 0x99, 0x1e, 0x97, 0x6a, 0x79, 0xd2}
};

static const GUID devinterface_audio_capture = {
    0x2eef81be, 0x33fa, 0x4800,
    {0x96, 0x70, 0x1c, 0xd4, 0x74, 0x97, 0x2c, 0x3f}
};

static const PROPERTYKEY wine_device_path = {
    {0xb3f8fa53, 0x0004, 0x438e,
     {0x90, 0x03, 0x51, 0xa4, 0x6e, 0x13, 0x9b, 0xfc}},
    2
};

static const PROPERTYKEY endpoint_channel_mask = {
    {0x1da5d803, 0xd492, 0x4edd,
     {0x8c, 0x23, 0xe0, 0xc0, 0xff, 0xee, 0x7f, 0x0e}},
    3
};

static void print_guid(const GUID *guid)
{
    fwprintf(stdout,
             L"{%08lx-%04x-%04x-%02x%02x-%02x%02x%02x%02x%02x%02x}",
             guid->Data1, guid->Data2, guid->Data3,
             guid->Data4[0], guid->Data4[1], guid->Data4[2],
             guid->Data4[3], guid->Data4[4], guid->Data4[5],
             guid->Data4[6], guid->Data4[7]);
}

static void print_store_value(IPropertyStore *store, const PROPERTYKEY *key,
                              const wchar_t *label)
{
    PROPVARIANT value;
    HRESULT hr;

    PropVariantInit(&value);
    hr = IPropertyStore_GetValue(store, key, &value);
    fwprintf(stdout, L"    %ls: ", label);
    if (FAILED(hr)) {
        fwprintf(stdout, L"unavailable hr=0x%08lx\n", (unsigned long)hr);
        return;
    }

    switch (value.vt) {
    case VT_EMPTY:
        fwprintf(stdout, L"empty\n");
        break;
    case VT_LPWSTR:
        fwprintf(stdout, L"%ls\n", value.pwszVal ? value.pwszVal : L"(null)");
        break;
    case VT_BSTR:
        fwprintf(stdout, L"%ls\n", value.bstrVal ? value.bstrVal : L"(null)");
        break;
    case VT_UI4:
        fwprintf(stdout, L"%lu (0x%08lx)\n", value.ulVal, value.ulVal);
        break;
    case VT_I4:
        fwprintf(stdout, L"%ld (0x%08lx)\n", value.lVal,
                 (unsigned long)value.lVal);
        break;
    case VT_CLSID:
        if (value.puuid)
            print_guid(value.puuid);
        else
            fwprintf(stdout, L"(null)");
        fwprintf(stdout, L"\n");
        break;
    default:
        fwprintf(stdout, L"type=%u\n", value.vt);
        break;
    }
    PropVariantClear(&value);
}

static void print_mix_format(IMMDevice *device)
{
    IAudioClient *client = NULL;
    WAVEFORMATEX *format = NULL;
    HRESULT hr;

    hr = IMMDevice_Activate(device, &IID_IAudioClient, CLSCTX_ALL, NULL,
                            (void **)&client);
    if (FAILED(hr)) {
        fwprintf(stdout, L"    mix-format: activate failed hr=0x%08lx\n",
                 (unsigned long)hr);
        return;
    }

    hr = IAudioClient_GetMixFormat(client, &format);
    if (SUCCEEDED(hr) && format) {
        DWORD channel_mask = 0;
        if (format->wFormatTag == WAVE_FORMAT_EXTENSIBLE &&
            format->cbSize >= sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)) {
            const WAVEFORMATEXTENSIBLE *extensible =
                (const WAVEFORMATEXTENSIBLE *)format;
            channel_mask = extensible->dwChannelMask;
        }
        fwprintf(stdout,
                 L"    mix-format: tag=0x%04x channels=%u rate=%lu "
                 L"bits=%u block=%u mask=0x%08lx\n",
                 format->wFormatTag, format->nChannels,
                 format->nSamplesPerSec, format->wBitsPerSample,
                 format->nBlockAlign, channel_mask);
    } else {
        fwprintf(stdout, L"    mix-format: failed hr=0x%08lx\n",
                 (unsigned long)hr);
    }

    CoTaskMemFree(format);
    IAudioClient_Release(client);
}

static void enumerate_mmdevices(EDataFlow flow, const wchar_t *label)
{
    IMMDeviceEnumerator *enumerator = NULL;
    IMMDeviceCollection *collection = NULL;
    HRESULT hr;
    UINT count = 0;
    UINT index;

    fwprintf(stdout, L"[mmdevice-%ls]\n", label);
    hr = CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL,
                          &IID_IMMDeviceEnumerator, (void **)&enumerator);
    if (FAILED(hr)) {
        fwprintf(stdout, L"CoCreateInstance failed hr=0x%08lx\n",
                 (unsigned long)hr);
        return;
    }

    hr = IMMDeviceEnumerator_EnumAudioEndpoints(
        enumerator, flow, DEVICE_STATE_ACTIVE, &collection);
    if (FAILED(hr)) {
        fwprintf(stdout, L"EnumAudioEndpoints failed hr=0x%08lx\n",
                 (unsigned long)hr);
        IMMDeviceEnumerator_Release(enumerator);
        return;
    }

    hr = IMMDeviceCollection_GetCount(collection, &count);
    if (FAILED(hr)) {
        fwprintf(stdout, L"GetCount failed hr=0x%08lx\n", (unsigned long)hr);
        count = 0;
    }
    fwprintf(stdout, L"count=%u\n", count);

    for (index = 0; index < count; ++index) {
        IMMDevice *device = NULL;
        IPropertyStore *store = NULL;
        LPWSTR id = NULL;
        DWORD state = 0;

        hr = IMMDeviceCollection_Item(collection, index, &device);
        if (FAILED(hr)) {
            fwprintf(stdout, L"[%u] Item failed hr=0x%08lx\n", index,
                     (unsigned long)hr);
            continue;
        }

        IMMDevice_GetId(device, &id);
        IMMDevice_GetState(device, &state);
        fwprintf(stdout, L"[%u] id=%ls state=0x%08lx\n", index,
                 id ? id : L"(unavailable)", state);

        hr = IMMDevice_OpenPropertyStore(device, STGM_READ, &store);
        if (SUCCEEDED(hr)) {
            print_store_value(store, &PKEY_Device_FriendlyName,
                              L"friendly-name");
            print_store_value(store, &PKEY_DeviceInterface_FriendlyName,
                              L"interface-friendly-name");
            print_store_value(store, &PKEY_Device_ContainerId,
                              L"container-id");
            print_store_value(store, &PKEY_AudioEndpoint_FormFactor,
                              L"form-factor");
            print_store_value(store, &endpoint_channel_mask,
                              L"channel-mask");
            print_store_value(store, &wine_device_path,
                              L"wine-device-path");
            IPropertyStore_Release(store);
        } else {
            fwprintf(stdout,
                     L"    OpenPropertyStore failed hr=0x%08lx\n",
                     (unsigned long)hr);
        }

        print_mix_format(device);
        CoTaskMemFree(id);
        IMMDevice_Release(device);
    }

    IMMDeviceCollection_Release(collection);
    IMMDeviceEnumerator_Release(enumerator);
}

static void print_property(HDEVINFO devices, SP_DEVINFO_DATA *device,
                           DWORD property, const wchar_t *label)
{
    BYTE value[8192];
    DWORD type = 0;
    DWORD required = 0;

    if (SetupDiGetDeviceRegistryPropertyW(devices, device, property, &type,
                                          value, sizeof(value), &required)) {
        fwprintf(stdout, L"    %ls: %ls (type=%lu)\n", label,
                 (const wchar_t *)value, type);
    } else {
        fwprintf(stdout, L"    %ls: unavailable error=%lu required=%lu\n",
                 label, GetLastError(), required);
    }
}

static void print_instance_id(HDEVINFO devices, SP_DEVINFO_DATA *device)
{
    wchar_t value[4096];
    DWORD required = 0;

    if (SetupDiGetDeviceInstanceIdW(devices, device, value,
                                    ARRAYSIZE(value), &required)) {
        fwprintf(stdout, L"    instance-id: %ls\n", value);
    } else {
        fwprintf(stdout, L"    instance-id: unavailable error=%lu required=%lu\n",
                 GetLastError(), required);
    }
}

static void print_interface_path(HDEVINFO devices,
                                 SP_DEVICE_INTERFACE_DATA *interface_data)
{
    DWORD required = 0;
    PSP_DEVICE_INTERFACE_DETAIL_DATA_W detail;

    SetupDiGetDeviceInterfaceDetailW(devices, interface_data, NULL, 0,
                                     &required, NULL);
    if (!required) {
        fwprintf(stdout, L"    interface-path: unavailable error=%lu\n",
                 GetLastError());
        return;
    }

    detail = malloc(required);
    if (!detail) {
        fwprintf(stdout, L"    interface-path: allocation failed\n");
        return;
    }
    ZeroMemory(detail, required);
    detail->cbSize = sizeof(*detail);
    if (SetupDiGetDeviceInterfaceDetailW(devices, interface_data, detail,
                                         required, NULL, NULL)) {
        fwprintf(stdout, L"    interface-path: %ls\n", detail->DevicePath);
    } else {
        fwprintf(stdout, L"    interface-path: unavailable error=%lu\n",
                 GetLastError());
    }
    free(detail);
}

static void enumerate_interfaces(const wchar_t *label, const GUID *guid)
{
    HDEVINFO devices;
    DWORD index;

    fwprintf(stdout, L"[%ls]\n", label);
    devices = SetupDiGetClassDevsW(guid, NULL, NULL,
                                   DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (devices == INVALID_HANDLE_VALUE) {
        fwprintf(stdout, L"SetupDiGetClassDevsW failed error=%lu\n",
                 GetLastError());
        return;
    }

    for (index = 0;; ++index) {
        SP_DEVICE_INTERFACE_DATA interface_data;
        SP_DEVINFO_DATA device_data;
        BOOL interface_ok;
        BOOL device_ok;

        ZeroMemory(&interface_data, sizeof(interface_data));
        interface_data.cbSize = sizeof(interface_data);
        interface_ok = SetupDiEnumDeviceInterfaces(devices, NULL, guid, index,
                                                   &interface_data);
        if (!interface_ok) {
            DWORD error = GetLastError();
            fwprintf(stdout, L"enumeration-end index=%lu error=%lu\n",
                     index, error);
            break;
        }

        ZeroMemory(&device_data, sizeof(device_data));
        device_data.cbSize = sizeof(device_data);
        device_ok = SetupDiEnumDeviceInfo(devices, index, &device_data);

        fwprintf(stdout, L"[%lu] interface-flags=0x%08lx device-info=%d",
                 index, interface_data.Flags, device_ok);
        if (!device_ok)
            fwprintf(stdout, L" error=%lu", GetLastError());
        fwprintf(stdout, L"\n");

        print_interface_path(devices, &interface_data);
        if (device_ok) {
            print_instance_id(devices, &device_data);
            print_property(devices, &device_data, SPDRP_BASE_CONTAINERID,
                           L"base-container-id");
            print_property(devices, &device_data, SPDRP_FRIENDLYNAME,
                           L"friendly-name");
            print_property(devices, &device_data, SPDRP_DEVICEDESC,
                           L"description");
        }
    }

    SetupDiDestroyDeviceInfoList(devices);
}

int wmain(int argc, wchar_t **argv)
{
    HRESULT hr;

    if (argc != 2) {
        fwprintf(stderr, L"usage: %ls OUTPUT\n", argv[0]);
        return 2;
    }
    if (!_wfreopen(argv[1], L"w, ccs=UTF-8", stdout))
        return 3;

    hr = CoInitializeEx(NULL, COINIT_MULTITHREADED);
    if (FAILED(hr)) {
        fwprintf(stdout, L"CoInitializeEx failed hr=0x%08lx\n",
                 (unsigned long)hr);
        return 4;
    }

    /* This also forces Wine's current audio backend enumeration before the
     * SetupAPI view below is captured. */
    enumerate_mmdevices(eRender, L"render");
    enumerate_mmdevices(eCapture, L"capture");
    enumerate_interfaces(L"render", &devinterface_audio_render);
    enumerate_interfaces(L"capture", &devinterface_audio_capture);
    CoUninitialize();
    return 0;
}
