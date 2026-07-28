/**
 * The desktop shell.
 *
 * It decides where components sit and nothing else. There is no condition here
 * about *what* to show: every such decision lives in `@ds5bridge/components` or
 * `@ds5bridge/core`, which is what stops this and the Decky panel drifting.
 */

import {
  AudioSection,
  ConnectionNotice,
  Diagnostics,
  Distribution,
  LiveNumbers,
  StatusHeader,
  defaultTokens,
  useBridge,
  type Tokens,
} from "@ds5bridge/components";
import { PROTOCOL_VERSION } from "@ds5bridge/core";

import { connect } from "./transport.js";

/** A little roomier than the Decky panel, which is the only difference allowed. */
const tokens: Tokens = { ...defaultTokens, fontSize: 14, gap: 10, surface: "#101014" };

export function App() {
  const bridge = useBridge(connect);

  return (
    <main
      style={{
        maxWidth: 880,
        margin: "0 auto",
        padding: tokens.gap * 2,
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap * 1.5,
        fontFamily: "system-ui, sans-serif",
        color: tokens.text,
      }}
    >
      <ConnectionNotice connection={bridge.connection} tokens={tokens} />

      {/* Two columns where there is room, one where there is not: the same
          components the Decky panel stacks in a single narrow strip. */}
      <div
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(320px, 1fr))",
          gap: tokens.gap * 1.5,
          alignItems: "start",
        }}
      >
        <StatusHeader
          status={bridge.status}
          busy={bridge.busy}
          onToggle={bridge.toggle}
          tokens={tokens}
        />
        <LiveNumbers
          telemetry={bridge.telemetry}
          rateHz={bridge.rateHz}
          tokens={tokens}
        />
      </div>

      <AudioSection
        audio={bridge.status.audio}
        bridged={bridge.status.state === "bridged"}
        micLevel={bridge.telemetry?.mic_level ?? 0}
        onSpeaker={bridge.setSpeaker}
        onMic={bridge.setMic}
        onBuffer={bridge.setBuffer}
        onTrim={bridge.setTrim}
        onResetTrim={bridge.resetTrim}
        onSelfTest={bridge.selfTest}
        testing={bridge.testing}
        tokens={tokens}
      />
      <Distribution telemetry={bridge.telemetry} tokens={tokens} />

      {bridge.lastError ? (
        <p role="alert" style={{ margin: 0, color: tokens.poor }}>
          {bridge.lastError}
        </p>
      ) : null}

      <Diagnostics
        status={bridge.status}
        telemetry={bridge.telemetry}
        connection={bridge.connection}
        daemonVersion={PROTOCOL_VERSION}
        tokens={tokens}
      />
    </main>
  );
}
