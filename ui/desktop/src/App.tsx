/**
 * The desktop shell.
 *
 * It decides where components sit and nothing else. There is no condition here
 * about *what* to show: every such decision lives in `@ds5bridge/components` or
 * `@ds5bridge/core`, which is what stops this and the Decky panel drifting.
 */

import {
  BridgePanel,
  defaultTokens,
  useBridge,
  type Tokens,
} from "@ds5bridge/components";

import { connect } from "./transport.js";

/** A little roomier than the Decky panel, which is the only difference allowed. */
const tokens: Tokens = {
  ...defaultTokens,
  accent: "#38d6c1",
  fontSize: 14,
  gap: 10,
  surface: "#101014",
  surfaceRaised: "#18181d",
};

export function App() {
  const bridge = useBridge(connect);

  return (
    <main
      style={{
        maxWidth: 960,
        margin: "0 auto",
        padding: tokens.gap * 2,
        fontFamily: "system-ui, sans-serif",
        color: tokens.text,
      }}
    >
      <BridgePanel bridge={bridge} layout="wide" tokens={tokens} />
    </main>
  );
}
