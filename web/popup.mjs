const metaEl = document.getElementById("popup-meta");
const srcEl = document.getElementById("popup-src");
const tgtEl = document.getElementById("popup-tgt");
const copyBtn = document.getElementById("btn-copy");
const panelBtn = document.getElementById("btn-panel");
const closeBtn = document.getElementById("btn-close");

let latestTranslation = "";

function send(msg) {
  window.openidea?.postMessage?.(JSON.stringify(msg));
}

function renderPopup(res) {
  if (!res) return;
  const eng = res.engine || "";
  const srcLang = res.sourceLang || "auto";
  const tgtLang = res.targetLang || "";
  metaEl.textContent = `${eng} · ${srcLang} → ${tgtLang}`.trim();
  srcEl.textContent = res.originalText || "";
  latestTranslation = res.translation || "";
  tgtEl.textContent = latestTranslation;
}

window.openidea?.onMessage?.((raw) => {
  try {
    const msg = JSON.parse(raw);
    if (msg.op === "popup-result") {
      renderPopup(msg.result);
    } else if (msg.op === "translation-delta" && typeof msg.delta === "string") {
      latestTranslation += msg.delta;
      tgtEl.textContent = latestTranslation;
    } else if (msg.op === "init-state" && msg.lastResult) {
      renderPopup(msg.lastResult);
    }
  } catch {
    // ignore malformed push
  }
});

copyBtn?.addEventListener("click", () => {
  send({ op: "popup-copy", text: latestTranslation });
});
panelBtn?.addEventListener("click", () => {
  send({ op: "popup-open-panel" });
});
closeBtn?.addEventListener("click", () => {
  send({ op: "popup-close" });
});
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    send({ op: "popup-close" });
  }
});

send({ op: "ready" });
