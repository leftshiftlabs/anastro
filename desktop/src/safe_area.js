// Match the native backing view during page loads. Once loaded, the full-screen
// web view paints sheets and backdrops through the safe area itself.
(() => {
  if (window !== window.top) return;
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 1;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  const theme = matchMedia("(prefers-color-scheme: dark)");
  let frame;
  let previous;

  function sync() {
    frame = undefined;
    if (!context || !document.body || document.documentElement.classList.contains("scanning")) return;
    const bridge = window.__TAURI_INTERNALS__;
    if (!bridge) return;
    context.fillStyle = theme.matches ? "#1b1712" : "#f3f1ec";
    context.fillRect(0, 0, 1, 1);
    // Compose transparent backgrounds over the document, as the page does.
    for (const element of [document.documentElement, document.body]) {
      context.fillStyle = getComputedStyle(element).backgroundColor;
      context.fillRect(0, 0, 1, 1);
    }
    const color = [...context.getImageData(0, 0, 1, 1).data];
    const key = color.join(",");
    if (key === previous) return;
    previous = key;
    bridge.invoke("set_background", { color }).catch((error) => {
      previous = undefined;
      console.warn("Could not match the native background to the page", error);
    });
  }

  function schedule() {
    if (frame === undefined) frame = requestAnimationFrame(sync);
  }

  function start() {
    const observer = new MutationObserver(schedule);
    for (const element of [document.documentElement, document.body]) {
      observer.observe(element, { attributes: true, attributeFilter: ["class", "style"] });
    }
    theme.addEventListener("change", schedule);
    schedule();
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start, { once: true });
  else start();
})();
