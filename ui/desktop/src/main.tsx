import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App.js";

const root = document.getElementById("root");
if (!root) throw new Error("the window has no root element");

document.body.style.margin = "0";
document.body.style.background = "#0a0a0d";
document.body.style.minHeight = "100vh";

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
