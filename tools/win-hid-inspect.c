#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif

#include <windows.h>
#include <setupapi.h>
#include <hidsdi.h>
#include <hidpi.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

#ifndef SPDRP_BASE_CONTAINERID
#define SPDRP_BASE_CONTAINERID 0x00000024
#endif

static void print_last_error(const wchar_t *label)
{
    wprintf(L"    %ls: error=%lu\n", label, GetLastError());
}

static void print_registry_property(HDEVINFO devices, SP_DEVINFO_DATA *device,
                                    DWORD property, const wchar_t *label)
{
    BYTE value[4096];
    DWORD type = 0;
    DWORD required = 0;

    SetLastError(ERROR_SUCCESS);
    if (!SetupDiGetDeviceRegistryPropertyW(devices, device, property, &type,
                                           value, sizeof(value), &required)) {
        wprintf(L"    %ls: unavailable error=%lu required=%lu\n",
                label, GetLastError(), required);
        return;
    }

    if (type == REG_SZ || type == REG_EXPAND_SZ) {
        value[sizeof(value) - sizeof(wchar_t)] = 0;
        value[sizeof(value) - 1] = 0;
        wprintf(L"    %ls: %ls (type=%lu)\n", label,
                (const wchar_t *)value, type);
        return;
    }

    if (type == REG_MULTI_SZ) {
        const wchar_t *cursor = (const wchar_t *)value;
        int first = 1;
        wprintf(L"    %ls:", label);
        while (*cursor) {
            wprintf(L"%ls%ls", first ? L" " : L" | ", cursor);
            first = 0;
            cursor += wcslen(cursor) + 1;
        }
        wprintf(L" (type=%lu)\n", type);
        return;
    }

    wprintf(L"    %ls: type=%lu bytes=%lu\n", label, type, required);
}

static void print_hid_string(HANDLE handle, const wchar_t *label,
                             BOOLEAN (__stdcall *getter)(HANDLE, PVOID, ULONG))
{
    wchar_t value[256] = {0};

    SetLastError(ERROR_SUCCESS);
    if (getter(handle, value, sizeof(value)))
        wprintf(L"    %ls: %ls\n", label, value);
    else
        print_last_error(label);
}

static void print_feature(HANDLE handle, uint8_t report_id, DWORD length)
{
    uint8_t buffer[256] = {0};
    DWORD i;

    if (length > sizeof(buffer))
        return;
    buffer[0] = report_id;
    SetLastError(ERROR_SUCCESS);
    if (!HidD_GetFeature(handle, buffer, length)) {
        wprintf(L"    feature 0x%02x len=%lu: error=%lu\n",
                report_id, length, GetLastError());
        return;
    }

    wprintf(L"    feature 0x%02x len=%lu:", report_id, length);
    for (i = 0; i < length; ++i)
        wprintf(L"%02x", buffer[i]);
    wprintf(L"\n");
}

int wmain(int argc, wchar_t **argv)
{
    GUID hid_guid;
    HDEVINFO devices;
    DWORD index;

    if (argc > 1 && !_wfreopen(argv[1], L"w, ccs=UTF-8", stdout))
        return 2;

    HidD_GetHidGuid(&hid_guid);
    devices = SetupDiGetClassDevsW(&hid_guid, NULL, NULL,
                                   DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (devices == INVALID_HANDLE_VALUE) {
        print_last_error(L"SetupDiGetClassDevsW");
        return 1;
    }

    wprintf(L"HID interface GUID={%08lx-%04x-%04x-%02x%02x-%02x%02x%02x%02x%02x%02x}\n",
            hid_guid.Data1, hid_guid.Data2, hid_guid.Data3,
            hid_guid.Data4[0], hid_guid.Data4[1], hid_guid.Data4[2],
            hid_guid.Data4[3], hid_guid.Data4[4], hid_guid.Data4[5],
            hid_guid.Data4[6], hid_guid.Data4[7]);

    for (index = 0;; ++index) {
        SP_DEVICE_INTERFACE_DATA interface_data = {
            .cbSize = sizeof(interface_data),
        };
        SP_DEVINFO_DATA device_data = {
            .cbSize = sizeof(device_data),
        };
        PSP_DEVICE_INTERFACE_DETAIL_DATA_W detail;
        DWORD required = 0;
        HANDLE handle;

        SetLastError(ERROR_SUCCESS);
        if (!SetupDiEnumDeviceInterfaces(devices, NULL, &hid_guid, index,
                                         &interface_data)) {
            DWORD error = GetLastError();
            wprintf(L"enumeration-end index=%lu error=%lu\n", index, error);
            break;
        }

        SetupDiGetDeviceInterfaceDetailW(devices, &interface_data, NULL, 0,
                                         &required, NULL);
        detail = (PSP_DEVICE_INTERFACE_DETAIL_DATA_W)calloc(1, required);
        if (!detail) {
            wprintf(L"[%lu] allocation failed size=%lu\n", index, required);
            continue;
        }
        detail->cbSize = sizeof(*detail);

        if (!SetupDiGetDeviceInterfaceDetailW(devices, &interface_data, detail,
                                              required, NULL, &device_data)) {
            wprintf(L"[%lu] detail failed error=%lu required=%lu\n",
                    index, GetLastError(), required);
            free(detail);
            continue;
        }

        wprintf(L"[%lu] path=%ls\n", index, detail->DevicePath);
        print_registry_property(devices, &device_data, SPDRP_HARDWAREID,
                                L"hardware-id");
        print_registry_property(devices, &device_data, SPDRP_DEVICEDESC,
                                L"description");
        print_registry_property(devices, &device_data, SPDRP_FRIENDLYNAME,
                                L"friendly-name");
        print_registry_property(devices, &device_data, SPDRP_BASE_CONTAINERID,
                                L"base-container-id");

        SetLastError(ERROR_SUCCESS);
        handle = CreateFileW(detail->DevicePath,
                             GENERIC_READ | GENERIC_WRITE,
                             FILE_SHARE_READ | FILE_SHARE_WRITE,
                             NULL, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, NULL);
        if (handle == INVALID_HANDLE_VALUE) {
            wprintf(L"    CreateFileW(rw,share-rw,overlapped): error=%lu\n",
                    GetLastError());
            free(detail);
            continue;
        }
        wprintf(L"    CreateFileW(rw,share-rw,overlapped): ok\n");

        {
            HIDD_ATTRIBUTES attributes = {
                .Size = sizeof(attributes),
            };
            SetLastError(ERROR_SUCCESS);
            if (HidD_GetAttributes(handle, &attributes)) {
                wprintf(L"    attributes: vid=%04x pid=%04x version=%04x\n",
                        attributes.VendorID, attributes.ProductID,
                        attributes.VersionNumber);
            } else {
                print_last_error(L"HidD_GetAttributes");
            }
        }

        print_hid_string(handle, L"manufacturer", HidD_GetManufacturerString);
        print_hid_string(handle, L"product", HidD_GetProductString);
        print_hid_string(handle, L"serial", HidD_GetSerialNumberString);

        {
            PHIDP_PREPARSED_DATA preparsed = NULL;
            SetLastError(ERROR_SUCCESS);
            if (HidD_GetPreparsedData(handle, &preparsed)) {
                HIDP_CAPS caps;
                NTSTATUS status = HidP_GetCaps(preparsed, &caps);
                if (status == HIDP_STATUS_SUCCESS) {
                    wprintf(L"    caps: usage-page=%04x usage=%04x input=%u output=%u feature=%u\n",
                            caps.UsagePage, caps.Usage,
                            caps.InputReportByteLength,
                            caps.OutputReportByteLength,
                            caps.FeatureReportByteLength);
                } else {
                    wprintf(L"    HidP_GetCaps: status=0x%08lx\n",
                            (unsigned long)status);
                }
                HidD_FreePreparsedData(preparsed);
            } else {
                print_last_error(L"HidD_GetPreparsedData");
            }
        }

        if (wcsstr(detail->DevicePath, L"vid_054c&pid_0ce6") ||
            wcsstr(detail->DevicePath, L"VID_054C&PID_0CE6")) {
            print_feature(handle, 0x09, 20);
            print_feature(handle, 0x20, 64);
            print_feature(handle, 0x22, 64);
        }

        CloseHandle(handle);
        free(detail);
    }

    SetupDiDestroyDeviceInfoList(devices);
    return 0;
}
