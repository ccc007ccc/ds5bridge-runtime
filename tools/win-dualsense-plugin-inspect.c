#define UNICODE
#define _UNICODE

#include <windows.h>

#include <stdio.h>
#include <wchar.h>

typedef void *(__cdecl *create_controller_fn)(void);
typedef int (__cdecl *controller_unary_fn)(void *controller);
typedef int (__cdecl *controller_api_fn)(void *controller, int api_type);

static FARPROC require_symbol(HMODULE module, const char *name)
{
    FARPROC symbol = GetProcAddress(module, name);
    if (!symbol)
        fwprintf(stdout, L"missing export %hs error=%lu\n", name, GetLastError());
    return symbol;
}

int wmain(int argc, wchar_t **argv)
{
    HMODULE module;
    create_controller_fn create_controller;
    controller_unary_fn initialize_controller;
    controller_unary_fn finalize_controller;
    controller_api_fn open_controller;
    controller_api_fn close_controller;
    controller_api_fn get_controller_handle;
    controller_api_fn get_controller_type;
    controller_api_fn get_connection_type;
    controller_api_fn get_is_connected;
    void *controller;
    int api_type;

    if (argc != 3) {
        fwprintf(stderr, L"usage: %ls DLL OUTPUT\n", argv[0]);
        return 2;
    }
    if (!_wfreopen(argv[2], L"w, ccs=UTF-8", stdout))
        return 3;

    module = LoadLibraryW(argv[1]);
    if (!module) {
        fwprintf(stdout, L"LoadLibraryW failed error=%lu path=%ls\n",
                 GetLastError(), argv[1]);
        return 4;
    }

    create_controller = (create_controller_fn)require_symbol(module, "createController");
    initialize_controller = (controller_unary_fn)require_symbol(module, "initializeController");
    finalize_controller = (controller_unary_fn)require_symbol(module, "finalizeController");
    open_controller = (controller_api_fn)require_symbol(module, "openController");
    close_controller = (controller_api_fn)require_symbol(module, "closeController");
    get_controller_handle = (controller_api_fn)require_symbol(module, "getControllerHandle");
    get_controller_type = (controller_api_fn)require_symbol(module, "getControllerType");
    get_connection_type = (controller_api_fn)require_symbol(module, "getControllerInfoConnType");
    get_is_connected = (controller_api_fn)require_symbol(module, "getControllerInfoIsConnected");

    if (!create_controller || !initialize_controller || !finalize_controller ||
        !open_controller || !close_controller || !get_controller_handle ||
        !get_controller_type || !get_connection_type || !get_is_connected) {
        FreeLibrary(module);
        return 5;
    }

    controller = create_controller();
    fwprintf(stdout, L"createController=%p\n", controller);
    if (!controller) {
        FreeLibrary(module);
        return 6;
    }

    for (api_type = 1; api_type <= 4; ++api_type)
        fwprintf(stdout, L"before-init api=%d handle=%d\n", api_type,
                 get_controller_handle(controller, api_type));

    fwprintf(stdout, L"initializeController=%d\n",
             initialize_controller(controller));
    Sleep(1500);

    for (api_type = 1; api_type <= 4; ++api_type) {
        int open_result = open_controller(controller, api_type);
        int handle;
        Sleep(250);
        handle = get_controller_handle(controller, api_type);
        fwprintf(stdout,
                 L"api=%d open=%d handle=%d type=%d conn=%d connected=%d\n",
                 api_type, open_result, handle,
                 get_controller_type(controller, api_type),
                 get_connection_type(controller, api_type),
                 get_is_connected(controller, api_type));
    }

    for (api_type = 4; api_type >= 1; --api_type)
        fwprintf(stdout, L"api=%d close=%d\n", api_type,
                 close_controller(controller, api_type));

    fwprintf(stdout, L"finalizeController=%d\n",
             finalize_controller(controller));
    FreeLibrary(module);
    return 0;
}
