/**
 * The Decky shell's transport: a callable to the Python backend.
 *
 * Same contract as the desktop shell's Tauri transport, different plumbing.
 * Neither knows anything about the protocol; both just move lines.
 */

import { addEventListener, call, removeEventListener } from "@decky/api";

import type { Transport } from "@ds5bridge/core";
import type { BootstrapAdapter, BootstrapResponse } from "@ds5bridge/components";

let nextConnectionId = 1;

class DeckyTransport implements Transport {
  private readonly connectionId = `decky-${nextConnectionId++}`;
  private lineHandler: ((line: string) => void) | null = null;
  private closeHandler: ((reason: string) => void) | null = null;

  private readonly onLineEvent = (connectionId: string, line: string) => {
    if (connectionId === this.connectionId) this.lineHandler?.(line);
  };
  private readonly onClosedEvent = (connectionId: string, reason: string) => {
    if (connectionId === this.connectionId) this.closeHandler?.(reason);
  };

  async attach(): Promise<void> {
    addEventListener<[string, string]>("control-line", this.onLineEvent);
    addEventListener<[string, string]>("control-closed", this.onClosedEvent);
    // Listeners first, so nothing the daemon says on connect is missed.
    const result = await call<[string], { ok: boolean; error?: string }>(
      "connect",
      this.connectionId,
    );
    if (!result.ok) {
      this.close();
      throw new Error(result.error ?? "cannot reach the bridge daemon");
    }
  }

  async send(line: string): Promise<void> {
    const result = await call<[string, string], { ok: boolean; error?: string }>(
      "send",
      this.connectionId,
      line,
    );
    if (!result.ok) throw new Error(result.error ?? "send failed");
  }

  onLine(handler: (line: string) => void): void {
    this.lineHandler = handler;
  }

  onClose(handler: (reason: string) => void): void {
    this.closeHandler = handler;
  }

  close(): void {
    removeEventListener("control-line", this.onLineEvent);
    removeEventListener("control-closed", this.onClosedEvent);
    void call<[string], unknown>("close", this.connectionId).catch(() => {});
  }
}

/** Open a connection, or throw so the shared client's backoff takes over. */
export async function connect(): Promise<Transport> {
  const transport = new DeckyTransport();
  await transport.attach();
  return transport;
}

/** The only fixed system operations exposed by the root Decky backend. */
export const bootstrapAdapter: BootstrapAdapter = {
  status: () => call<[], BootstrapResponse>("bootstrap_status"),
  install: () => call<[], BootstrapResponse>("bootstrap_install"),
  activate: () => call<[], BootstrapResponse>("bootstrap_activate"),
  remove: () => call<[], BootstrapResponse>("bootstrap_remove"),
  purge: () => call<[], BootstrapResponse>("bootstrap_purge"),
};
