import { definePlugin } from "@decky/api";
import { staticClasses } from "@decky/ui";
import { FaGamepad } from "react-icons/fa";

import { useBootstrap, useBridge } from "@ds5bridge/components";
import { t } from "@ds5bridge/core";

import { DeckyPanel } from "./panel.js";
import { installStyles } from "./styles.js";
import { bootstrapAdapter, connect } from "./transport.js";

function Panel() {
  const bridge = useBridge(connect, { hz: 8 });
  const bootstrap = useBootstrap(bootstrapAdapter, true);
  return <DeckyPanel bridge={bridge} {...(bootstrap ? { bootstrap } : {})} />;
}

export default definePlugin(() => {
  const removeStyles = installStyles();
  return {
    name: "DS5 Bridge",
    titleView: <div className={staticClasses.Title}>{t("app.title")}</div>,
    content: <Panel />,
    icon: <FaGamepad />,
    onDismount() {
      removeStyles();
    },
  };
});
