/**
 * The Decky shell.
 *
 * One narrow column, because the Quick Access panel is about 300 px wide and
 * scrolls. It decides where components sit and nothing else: every decision
 * about *what* to show lives in `@ds5bridge/components` or `@ds5bridge/core`,
 * so this panel and the desktop window cannot disagree.
 */

import { Focusable, definePlugin, staticClasses } from "@decky/ui";
import { FaGamepad } from "react-icons/fa";

import {
  BridgePanel,
  ControlsProvider,
  defaultTokens,
  useBootstrap,
  useBridge,
  type Tokens,
} from "@ds5bridge/components";

import { bootstrapAdapter, connect } from "./transport.js";
import { deckyControls } from "./controls.js";

/**
 * Steam supplies its own theme, so the surfaces are transparent and the panel
 * inherits whatever is behind it. This token set is the only styling difference
 * permitted between the two shells.
 */
const tokens: Tokens = {
  ...defaultTokens,
  accent: "#38d6c1",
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
  const bootstrap = useBootstrap(bootstrapAdapter, true);

  return (
    <Focusable flow-children="column" style={{ width: "100%" }}>
      <ControlsProvider controls={deckyControls}>
        <BridgePanel
          bridge={bridge}
          bootstrap={bootstrap}
          layout="compact"
          tokens={tokens}
        />
      </ControlsProvider>
    </Focusable>
  );
}

export default definePlugin(() => ({
  name: "DS5 Bridge",
  titleView: <div className={staticClasses.Title}>DS5 Bridge</div>,
  content: <Panel />,
  icon: <FaGamepad />,
}));
