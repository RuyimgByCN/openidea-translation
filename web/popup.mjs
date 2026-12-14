const cardEl = document.getElementById("popup-card");
const metaEl = document.getElementById("popup-meta");
const srcEl = document.getElementById("popup-src");
const tgtEl = document.getElementById("popup-tgt");
const copyBtn = document.getElementById("btn-copy");
const panelBtn = document.getElementById("btn-panel");
const closeBtn = document.getElementById("btn-close");

const VALID_ANCHORS = new Set([
  "top-left",
  "top-center",
  "top-right",
  "middle-left",
  "center",
  "middle-right",
  "bottom-left",
  "bottom-center",
  "bottom-right",
]);

let latestTranslation = "";
let desiredAnchor = null;
let placedAnchor = null;
let placedHeight = null;
let rafPlaceId = 0;

function send(msg) {
  window.openidea?.postMessage?.(JSON.stringify(msg));
}

function applyPlacement(requestedAnchor) {
  if (typeof requestedAnchor === "string" && VALID_ANCHORS.has(requestedAnchor)) {
    desiredAnchor = requestedAnchor;
  }
  const placeApi = window.openidea?.overlay?.place;
  if (!placeApi) return;

  if (rafPlaceId) cancelAnimationFrame(rafPlaceId);
  rafPlaceId = requestAnimationFrame(() => {
    rafPlaceId = 0;
    const rawH = cardEl
      ? Math.ceil(cardEl.getBoundingClientRect().height) + 2
      : 240;
    const nextHeight = Math.max(96, Math.min(460, rawH));
    const anchorToPlace = desiredAnchor;
    if (anchorToPlace === placedAnchor && nextHeight === placedHeight) {
      return;
    }
    const opts = { height: nextHeight };
    if (anchorToPlace) opts.anchor = anchorToPlace;
    placedAnchor = anchorToPlace;
    placedHeight = nextHeight;
    Promise.resolve(placeApi(opts)).catch(() => {});
  });
}

function renderPopup(res, anchor) {
  if (!res) return;
  const eng = res.engine || "";
  const srcLang = res.sourceLang || "auto";
  const tgtLang = res.targetLang || "";
  metaEl.textContent = `${eng} · ${srcLang} → ${tgtLang}`.trim();
  srcEl.textContent = res.originalText || "";
  latestTranslation = res.translation || "";
  tgtEl.textContent = latestTranslation;
  applyPlacement(anchor);
}

window.openidea?.onMessage?.((raw) => {
  try {
    const msg = JSON.parse(raw);
    if (msg.op === "popup-result") {
      renderPopup(msg.result, msg.anchor);
    } else if (msg.op === "translation-delta" && typeof msg.delta === "string") {
      latestTranslation += msg.delta;
      tgtEl.textContent = latestTranslation;
      applyPlacement(null);
    } else if (msg.op === "init-state" && msg.lastResult) {
      renderPopup(msg.lastResult, msg.anchor);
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
