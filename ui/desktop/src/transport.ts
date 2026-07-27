/**
 * The desktop shell's transport: Tauri commands in, Tauri events out.
 *
 * Everything protocol-shaped lives in `@ds5bridge/core`. This file only knows
 * how bytes cross the webview boundary, which is the one thing that genuinely
 * differs between this shell and the Decky one.
 */

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type { Transport } from "@ds5bridge/core";

class TauriTransport implements Transport {
  private lineHandler: ((line: string) => void) | null = null;
  private closeHandler: ((reason: string) => void) | null = null;
  private unlisten: UnlistenFn[] = [];

  async attach(): Promise<void> {
    this.unlisten.push(
      await listen<string>("control-line", (event) => {
        this.lineHandler?.(event.payload);
      }),
    );
    this.unlisten.push(
      await listen<string>("control-closed", (event) => {
        this.closeHandler?.(event.payload);
      }),
    );
    // Connecting after the listeners are attached, so nothing the daemon says
    // immediately on connect can be missed.
    await invoke("control_connect");
  }

  async send(line: string): Promise<void> {
    await invoke("control_send", { line });
  }

  onLine(handler: (line: string) => void): void {
    this.lineHandler = handler;
  }

  onClose(handler: (reason: string) => void): void {
    this.closeHandler = handler;
  }

  close(): void {
    for (const off of this.unlisten) off();
    this.unlisten = [];
    void invoke("control_close").catch(() => {});
  }
}

/**
 * Open a connection, or throw so the client's backoff takes over.
 *
 * Reconnection is not attempted here: the shared client already owns that
 * schedule, and a second opinion about whether we are connected is exactly the
 * kind of divergence this architecture is arranged to prevent.
 */
export async function connect(): Promise<Transport> {
  const transport = new TauriTransport();
  await transport.attach();
  return transport;
}
