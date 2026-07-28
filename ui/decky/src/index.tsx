/**
 * The Decky shell.
 *
 * One narrow column, because the Quick Access panel is about 300 px wide and
 * scrolls. It decides where components sit and nothing else: every decision
 * about *what* to show lives in `@ds5bridge/components` or `@ds5bridge/core`,
 * so this panel and the desktop window cannot disagree.
 */

import { definePlugin, staticClasses } from "@decky/ui";
import { FaGamepad } from "react-icons/fa";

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

/**
 * Steam supplies its own theme, so the surfaces are transparent and the panel
 * inherits whatever is behind it. This token set is the only styling difference
 * permitted between the two shells.
 */
const tokens: Tokens = {
  ...defaultTokens,
  surface: "transparent",
  surfaceRaised: "rgba(255,255,255,0.06)",
  border: "rgba(255,255,255,0.12)",
  text: "inherit",
  fontSize: 13,
  gap: 8,
};

function Panel() {
  // Slower than the desktop window: the Quick Access panel is drawn over a
  // running game, and the daemon caps this anyway.
  const bridge = useBridge(connect, { hz: 8 });

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap }}>
      <ConnectionNotice connection={bridge.connection} tokens={tokens} />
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
    </div>
  );
}

export default definePlugin(() => ({
  name: "DS5 Bridge",
  titleView: <div className={staticClasses.Title}>DS5 Bridge</div>,
  content: <Panel />,
  icon: <FaGamepad />,
}));
