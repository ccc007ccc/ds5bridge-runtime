#include <windows.h>

#include <stdio.h>
#include <wchar.h>

typedef void *(__cdecl *create_controller_fn)(void);
typedef int (__cdecl *controller_unary_fn)(void *controller);
typedef int (__cdecl *controller_api_fn)(void *controller, int api_type);
typedef int (__cdecl *trigger_feedback_fn)(void *controller, int api_type,
                                           unsigned char trigger,
                                           unsigned char position,
                                           unsigned char strength);
typedef int (__cdecl *trigger_off_fn)(void *controller, int api_type,
                                      unsigned char trigger);

static FARPROC require_symbol(HMODULE module, const char *name)
{
    FARPROC symbol = GetProcAddress(module, name);
    if (!symbol)
        fwprintf(stdout, L"missing export %hs error=%lu\n", name,
                 GetLastError());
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
    controller_api_fn get_controller_type;
    controller_api_fn get_connection_type;
    controller_api_fn get_is_connected;
    trigger_feedback_fn set_trigger_feedback;
    trigger_off_fn set_trigger_off;
    void *controller;
    const int api_type = 1;
    int open_result;
    int effect_left_result = -1;
    int effect_right_result = -1;
    int off_left_result = -1;
    int off_right_result = -1;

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

    create_controller =
        (create_controller_fn)require_symbol(module, "createController");
    initialize_controller = (controller_unary_fn)require_symbol(
        module, "initializeController");
    finalize_controller =
        (controller_unary_fn)require_symbol(module, "finalizeController");
    open_controller =
        (controller_api_fn)require_symbol(module, "openController");
    close_controller =
        (controller_api_fn)require_symbol(module, "closeController");
    get_controller_type =
        (controller_api_fn)require_symbol(module, "getControllerType");
    get_connection_type = (controller_api_fn)require_symbol(
        module, "getControllerInfoConnType");
    get_is_connected = (controller_api_fn)require_symbol(
        module, "getControllerInfoIsConnected");
    set_trigger_feedback = (trigger_feedback_fn)require_symbol(
        module, "setTriggerEffectFeedback");
    set_trigger_off =
        (trigger_off_fn)require_symbol(module, "setTriggerEffectOff");

    if (!create_controller || !initialize_controller || !finalize_controller ||
        !open_controller || !close_controller || !get_controller_type ||
        !get_connection_type || !get_is_connected || !set_trigger_feedback ||
        !set_trigger_off) {
        FreeLibrary(module);
        return 5;
    }

    controller = create_controller();
    fwprintf(stdout, L"createController=%p\n", controller);
    if (!controller) {
        FreeLibrary(module);
        return 6;
    }

    fwprintf(stdout, L"initializeController=%d\n",
             initialize_controller(controller));
    Sleep(750);

    open_result = open_controller(controller, api_type);
    Sleep(250);
    fwprintf(stdout,
             L"api=%d open=%d type=%d conn=%d connected=%d\n", api_type,
             open_result, get_controller_type(controller, api_type),
             get_connection_type(controller, api_type),
             get_is_connected(controller, api_type));

    if (get_is_connected(controller, api_type)) {
        /* The library exposes the two trigger slots as 0 and 1.  Exercise
         * them independently: its third enum value enables both valid bits
         * but only populates one effect slot.  Position and strength are
         * deliberately moderate, and both slots are always cleared. */
        effect_left_result =
            set_trigger_feedback(controller, api_type, 0, 4, 5);
        effect_right_result =
            set_trigger_feedback(controller, api_type, 1, 4, 5);
        fwprintf(stdout, L"setTriggerEffectFeedback left=%d right=%d\n",
                 effect_left_result, effect_right_result);
        fflush(stdout);
        Sleep(1000);
        off_left_result = set_trigger_off(controller, api_type, 0);
        off_right_result = set_trigger_off(controller, api_type, 1);
        fwprintf(stdout, L"setTriggerEffectOff left=%d right=%d\n",
                 off_left_result, off_right_result);
        Sleep(250);
    }

    fwprintf(stdout, L"closeController=%d\n",
             close_controller(controller, api_type));
    fwprintf(stdout, L"finalizeController=%d\n",
             finalize_controller(controller));
    FreeLibrary(module);
    return effect_left_result < 0 || effect_right_result < 0 ||
                   off_left_result < 0 || off_right_result < 0
               ? 7
               : 0;
}
