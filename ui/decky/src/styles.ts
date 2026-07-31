const STYLE_ID = "ds5bridge-decky-styles";

const css = `
.ds5b-root { width: 100%; max-width: 100%; min-width: 0; padding: 0 0 16px; color: inherit; box-sizing: border-box; }
.ds5b-root *, .ds5b-root *::before, .ds5b-root *::after { box-sizing: border-box; min-width: 0; }
.ds5b-page { animation: ds5b-enter 150ms ease-out; }
.ds5b-header { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; padding: 4px 4px 12px; }
.ds5b-brand { display: flex; align-items: center; gap: 8px; }
.ds5b-brand-mark { width: 28px; height: 28px; flex: 0 0 auto; display: grid; place-items: center; border-radius: 8px; color: #071d1a; background: #38d6c1; }
.ds5b-title { font-size: 16px; font-weight: 600; line-height: 20px; }
.ds5b-subtitle, .ds5b-muted { color: rgba(255,255,255,.66); }
.ds5b-subtitle { font-size: 12px; line-height: 16px; }
.ds5b-badge { max-width: 48%; border: 1px solid rgba(255,255,255,.14); border-radius: 999px; padding: 4px 8px; font-size: 11px; line-height: 14px; overflow-wrap: anywhere; text-align: right; }
.ds5b-badge--good { color: #8ce0a7; border-color: rgba(103,197,135,.35); background: rgba(103,197,135,.10); }
.ds5b-badge--warn { color: #f4cc75; border-color: rgba(233,180,76,.35); background: rgba(233,180,76,.10); }
.ds5b-badge--bad { color: #ff9aa2; border-color: rgba(242,109,120,.35); background: rgba(242,109,120,.10); }
.ds5b-note { border-left: 3px solid #e9b44c; border-radius: 4px; padding: 8px 10px; background: rgba(233,180,76,.08); font-size: 12px; line-height: 17px; overflow-wrap: anywhere; }
.ds5b-note--bad { border-left-color: #f26d78; background: rgba(242,109,120,.08); }
.ds5b-note--good { border-left-color: #67c587; background: rgba(103,197,135,.08); }
.ds5b-action-item, .ds5b-action-field { width: 100%; max-width: 100%; }
.ds5b-action-field { min-height: 48px; overflow-wrap: anywhere; }
.ds5b-action-item + .ds5b-action-item { margin-top: 4px; }
.ds5b-modal-actions { display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.ds5b-action-trailing { display: inline-flex; flex: 0 0 auto; align-items: center; margin-left: 8px; }
.ds5b-page-back { margin-bottom: 4px; }
.ds5b-helper { color: rgba(255,255,255,.66); font-size: 12px; line-height: 17px; padding: 0 4px 8px; overflow-wrap: anywhere; }
.ds5b-stats { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; padding: 4px; }
.ds5b-stat { border: 1px solid rgba(255,255,255,.10); border-radius: 8px; background: rgba(255,255,255,.05); padding: 8px; }
.ds5b-stat-label { color: rgba(255,255,255,.58); font-size: 11px; line-height: 14px; }
.ds5b-stat-value { margin-top: 2px; font-size: 13px; line-height: 18px; overflow-wrap: anywhere; }
.ds5b-rows { padding: 4px; }
.ds5b-row { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; min-height: 30px; padding: 4px 0; border-bottom: 1px solid rgba(255,255,255,.07); }
.ds5b-row:last-child { border-bottom: 0; }
.ds5b-row-label { flex: 1 1 44%; color: rgba(255,255,255,.58); overflow-wrap: anywhere; }
.ds5b-row-value { flex: 1 1 56%; color: rgba(255,255,255,.78); text-align: right; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.ds5b-code { display: block; white-space: pre-wrap; overflow-wrap: anywhere; font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 11px; line-height: 16px; }
.ds5b-progress { width: 100%; padding: 4px; }
.ds5b-progress-history { margin: 4px 4px 8px 22px; padding: 0; color: rgba(255,255,255,.66); font-size: 12px; line-height: 17px; }
.ds5b-meter { height: 6px; margin: 4px; border-radius: 3px; background: rgba(255,255,255,.08); overflow: hidden; }
.ds5b-meter > span { display: block; height: 100%; background: #67c587; transition: width 80ms linear; }
@keyframes ds5b-enter { from { opacity: .55; transform: translateY(3px); } to { opacity: 1; transform: translateY(0); } }
@media (prefers-reduced-motion: reduce) { .ds5b-page { animation: none; } }
`;

export function installStyles(): () => void {
  const existing = document.getElementById(STYLE_ID);
  if (existing) return () => undefined;
  const style = document.createElement("style");
  style.id = STYLE_ID;
  style.textContent = css;
  document.head.appendChild(style);
  return () => style.remove();
}
