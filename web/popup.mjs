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
let placedWidth = null;
let placedHeight = null;
let rafPlaceId = 0;

let popupConfig = {
  width: 460,
  height: 460,
  adaptiveHeight: true,
};

function clampInt(val, min, max, fallback) {
  const n = Number(val);
  if (!Number.isFinite(n)) return fallback;
  return Math.max(min, Math.min(max, Math.round(n)));
}

function send(msg) {
  window.openidea?.postMessage?.(JSON.stringify(msg));
}

function updatePopupConfig(cfg) {
  if (!cfg || typeof cfg !== "object") return;
  popupConfig = {
    width: clampInt(cfg.width, 240, 800, popupConfig.width),
    height: clampInt(cfg.height, 160, 800, popupConfig.height),
    adaptiveHeight:
      typeof cfg.adaptiveHeight === "boolean"
        ? cfg.adaptiveHeight
        : popupConfig.adaptiveHeight,
  };
  applyLayoutVars();
}

function applyLayoutVars() {
  const maxH = popupConfig.height;
  document.documentElement.style.setProperty("--popup-max-h", `${maxH}px`);
  const chromeH =
    (cardEl ? parseFloat(getComputedStyle(cardEl).paddingTop) + parseFloat(getComputedStyle(cardEl).paddingBottom) + 2 : 22) +
    (metaEl?.parentElement ? Math.ceil(metaEl.parentElement.getBoundingClientRect().height) + 6 : 26) +
    (srcEl && srcEl.textContent ? Math.min(64, Math.ceil(srcEl.scrollHeight)) + 6 : 0);
  const tgtMaxH = Math.max(60, maxH - chromeH);
  document.documentElement.style.setProperty("--popup-tgt-max-h", `${tgtMaxH}px`);
  if (cardEl) {
    cardEl.classList.toggle("fixed", !popupConfig.adaptiveHeight);
  }
}

function measureAdaptiveHeight() {
  if (!cardEl) return Math.min(240, popupConfig.height);
  const pad =
    parseFloat(getComputedStyle(cardEl).paddingTop) +
    parseFloat(getComputedStyle(cardEl).paddingBottom) +
    4;
  const hdrH = metaEl?.parentElement
    ? Math.ceil(metaEl.parentElement.getBoundingClientRect().height) + 6
    : 26;
  const srcH =
    srcEl && srcEl.textContent
      ? Math.min(64, Math.ceil(srcEl.scrollHeight)) + 6
      : 0;
  const tgtH = tgtEl ? Math.ceil(tgtEl.scrollHeight) : 40;
  const rawH = Math.ceil(pad + hdrH + srcH + tgtH);
  return Math.max(96, Math.min(popupConfig.height, rawH));
}

function applyPlacement(requestedAnchor, cfg) {
  if (cfg) updatePopupConfig(cfg);
  if (typeof requestedAnchor === "string" && VALID_ANCHORS.has(requestedAnchor)) {
    desiredAnchor = requestedAnchor;
  }
  const placeApi = window.openidea?.overlay?.place;
  if (!placeApi) return;

  if (rafPlaceId) cancelAnimationFrame(rafPlaceId);
  rafPlaceId = requestAnimationFrame(() => {
    rafPlaceId = 0;
    applyLayoutVars();
    const nextWidth = popupConfig.width;
    const widthChanged = nextWidth !== placedWidth;
    const nextHeight = popupConfig.adaptiveHeight
      ? measureAdaptiveHeight()
      : popupConfig.height;
    const anchorToPlace = desiredAnchor;
    if (
      anchorToPlace === placedAnchor &&
      nextWidth === placedWidth &&
      nextHeight === placedHeight
    ) {
      return;
    }
    const opts = { width: nextWidth, height: nextHeight };
    if (anchorToPlace) opts.anchor = anchorToPlace;
    placedAnchor = anchorToPlace;
    placedWidth = nextWidth;
    placedHeight = nextHeight;
    Promise.resolve(placeApi(opts))
      .then(() => {
        // Re-measure height once after width change settles line wrapping in adaptive mode.
        if (widthChanged && popupConfig.adaptiveHeight) {
          requestAnimationFrame(() => {
            applyLayoutVars();
            const wrappedH = measureAdaptiveHeight();
            if (wrappedH !== placedHeight) {
              placedHeight = wrappedH;
              Promise.resolve(placeApi({ height: wrappedH })).catch(() => {});
            }
          });
        }
      })
      .catch(() => {});
  });
}

function renderPopup(res, anchor, cfg) {
  if (cfg) updatePopupConfig(cfg);
  if (!res) return;
  const eng = res.engine || "";
  const srcLang = res.sourceLang || "auto";
  const tgtLang = res.targetLang || "";
  metaEl.textContent = `${eng} · ${srcLang} → ${tgtLang}`.trim();
  srcEl.textContent = res.originalText || "";
  latestTranslation = res.translation || "";
  tgtEl.textContent = latestTranslation;
  applyPlacement(anchor, null);
}

window.openidea?.onMessage?.((raw) => {
  try {
    const msg = JSON.parse(raw);
    if (msg.op === "popup-result") {
      renderPopup(msg.result, msg.anchor, msg.popupConfig);
    } else if (msg.op === "popup-config") {
      applyPlacement(msg.anchor, msg.popupConfig);
    } else if (msg.op === "translation-delta" && typeof msg.delta === "string") {
      latestTranslation += msg.delta;
      tgtEl.textContent = latestTranslation;
      applyPlacement(null, null);
    } else if (msg.op === "init-state" && msg.lastResult) {
      renderPopup(msg.lastResult, msg.anchor, msg.popupConfig);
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
