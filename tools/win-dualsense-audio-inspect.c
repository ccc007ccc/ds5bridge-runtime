#include <windows.h>

#include <stdio.h>
#include <wchar.h>

typedef void *(__cdecl *create_object_fn)(void);
typedef int (__cdecl *controller_unary_fn)(void *controller);
typedef int (__cdecl *controller_api_fn)(void *controller, int api_type);
typedef unsigned char (__cdecl *play_wav_fn)(void *controller, int api_type,
                                             void *audio_player,
                                             const wchar_t *path,
                                             unsigned char loop);
typedef unsigned char (__cdecl *audio_query_fn)(void *audio_player);
typedef void (__cdecl *audio_close_fn)(void *audio_player);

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
    create_object_fn create_controller;
    create_object_fn create_audio_player;
    controller_unary_fn initialize_controller;
    controller_unary_fn finalize_controller;
    controller_api_fn open_controller;
    controller_api_fn close_controller;
    controller_api_fn get_controller_type;
    controller_api_fn get_connection_type;
    controller_api_fn get_is_connected;
    play_wav_fn play_wav;
    audio_query_fn is_playing;
    audio_close_fn close_audio;
    void *controller;
    void *audio_player;
    const int api_type = 1;
    unsigned char play_result = 0;
    DWORD waited_ms = 0;

    if (argc != 4) {
        fwprintf(stderr, L"usage: %ls DLL WAV OUTPUT\n", argv[0]);
        return 2;
    }
    if (!_wfreopen(argv[3], L"w, ccs=UTF-8", stdout))
        return 3;

    module = LoadLibraryW(argv[1]);
    if (!module) {
        fwprintf(stdout, L"LoadLibraryW failed error=%lu path=%ls\n",
                 GetLastError(), argv[1]);
        return 4;
    }

    create_controller =
        (create_object_fn)require_symbol(module, "createController");
    create_audio_player =
        (create_object_fn)require_symbol(module, "createAudioPlayer");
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
    play_wav = (play_wav_fn)require_symbol(module, "playWavFile");
    is_playing = (audio_query_fn)require_symbol(module, "isPlaying");
    close_audio = (audio_close_fn)require_symbol(module, "closeXAudio2");

    if (!create_controller || !create_audio_player || !initialize_controller ||
        !finalize_controller || !open_controller || !close_controller ||
        !get_controller_type || !get_connection_type || !get_is_connected ||
        !play_wav || !is_playing || !close_audio) {
        FreeLibrary(module);
        return 5;
    }

    controller = create_controller();
    audio_player = create_audio_player();
    fwprintf(stdout, L"createController=%p createAudioPlayer=%p\n",
             controller, audio_player);
    if (!controller || !audio_player) {
        FreeLibrary(module);
        return 6;
    }

    fwprintf(stdout, L"initializeController=%d\n",
             initialize_controller(controller));
    Sleep(750);
    fwprintf(stdout, L"openController=%d\n",
             open_controller(controller, api_type));
    Sleep(250);
    fwprintf(stdout, L"api=%d type=%d conn=%d connected=%d\n", api_type,
             get_controller_type(controller, api_type),
             get_connection_type(controller, api_type),
             get_is_connected(controller, api_type));

    if (get_is_connected(controller, api_type)) {
        play_result =
            play_wav(controller, api_type, audio_player, argv[2], 0);
        fwprintf(stdout, L"playWavFile=%u path=%ls\n", play_result, argv[2]);
        fflush(stdout);
        while (is_playing(audio_player) && waited_ms < 5000) {
            Sleep(50);
            waited_ms += 50;
        }
        fwprintf(stdout, L"playback_wait_ms=%lu still_playing=%u\n",
                 waited_ms, is_playing(audio_player));
    }

    close_audio(audio_player);
    fwprintf(stdout, L"closeController=%d\n",
             close_controller(controller, api_type));
    fwprintf(stdout, L"finalizeController=%d\n",
             finalize_controller(controller));
    FreeLibrary(module);
    return play_result ? 0 : 7;
}
