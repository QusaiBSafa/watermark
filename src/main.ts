import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";

// ---------- Types (mirror crates/watermark-core) ----------

type Anchor =
  | "top-left" | "top-center" | "top-right"
  | "center-left" | "center" | "center-right"
  | "bottom-left" | "bottom-center" | "bottom-right";
type Quality = "visually-lossless" | "lossless" | "fast";
type OutputFormat = "keep-source" | "mp4" | "mov" | "mkv";

interface Settings {
  anchor: Anchor;
  marginXPct: number;
  marginYPct: number;
  scalePct: number;
  opacity: number;
  start: number | null;
  end: number | null;
  quality: Quality;
  outputFormat: OutputFormat;
  outputDir: string | null;
  suffix: string;
}

interface Env {
  tools: { ffmpeg: string; ffprobe: string };
  version: string;
  major: number;
  encoders: string[];
  hw: { kind: string; h264: string; hevc: string | null; device: string | null } | null;
}

interface Probe {
  formatName: string;
  duration: number;
  bitRate: number | null;
  videoCodec: string;
  profile: string | null;
  width: number;
  height: number;
  rotation: number;
  pixFmt: string;
  frameRate: string | null;
  videoBitRate: number | null;
  colorPrimaries: string | null;
  colorTransfer: string | null;
  audioCodecs: string[];
  subtitleCodecs: string[];
}

type Status = "probing" | "queued" | "running" | "done" | "failed" | "cancelled";

interface Item {
  id: string;
  path: string;
  name: string;
  status: Status;
  probe?: Probe;
  percent: number;
  eta?: number | null;
  speed?: number | null;
  output?: string;
  error?: string;
  notes: string[];
  command?: string;
  encoder?: string;
}

// ---------- State ----------

const DEFAULTS: Settings = {
  anchor: "bottom-right",
  marginXPct: 3,
  marginYPct: 3,
  scalePct: 15,
  opacity: 1,
  start: null,
  end: null,
  quality: "visually-lossless",
  outputFormat: "keep-source",
  outputDir: null,
  suffix: "_wm",
};

const VIDEO_EXT = ["mp4", "mov", "m4v", "mkv", "webm", "avi", "mts", "m2ts", "ts", "flv", "wmv", "mpg", "mpeg", "3gp"];
const IMAGE_EXT = ["png", "jpg", "jpeg", "webp", "gif", "svg", "bmp", "tif", "tiff"];

const store = {
  get<T>(key: string, fallback: T): T {
    try {
      const v = localStorage.getItem(key);
      return v === null ? fallback : (JSON.parse(v) as T);
    } catch {
      return fallback;
    }
  },
  set(key: string, value: unknown) {
    localStorage.setItem(key, JSON.stringify(value));
  },
};

let settings: Settings = { ...DEFAULTS, ...store.get<Partial<Settings>>("wm.settings", {}) };
let presets: Record<string, Settings> = store.get("wm.presets", {});
let logoPath: string | null = store.get<string | null>("wm.logo", null);
let ffmpegPath: string = store.get("wm.ffmpegPath", "");
let env: Env | null = null;
let items: Item[] = [];
let selectedId: string | null = null;
let running = false;
let cancelRequested = false;
let nextId = 1;

// ---------- Helpers ----------

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, props: Partial<HTMLElementTagNameMap[K]> & { className?: string } = {}, ...children: (Node | string)[]) {
  const e = document.createElement(tag);
  Object.assign(e, props);
  for (const c of children) e.append(c);
  return e;
}

const basename = (p: string) => p.split(/[\\/]/).pop() ?? p;
const ext = (p: string) => (p.split(".").pop() ?? "").toLowerCase();

function fmtTime(sec: number | null | undefined): string {
  if (sec == null || !isFinite(sec)) return "–";
  const s = Math.max(0, sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const rs = r < 10 ? `0${r.toFixed(r % 1 ? 1 : 0)}` : r.toFixed(r % 1 ? 1 : 0);
  return h ? `${h}:${String(m).padStart(2, "0")}:${rs}` : `${m}:${rs}`;
}

/** "83.5", "1:23.5" or "0:01:23" to seconds. Empty = null, bad = NaN. */
function parseTime(text: string): number | null {
  const t = text.trim();
  if (!t) return null;
  const parts = t.split(":").map(Number);
  if (parts.some((n) => isNaN(n) || n < 0) || parts.length > 3) return NaN;
  return parts.reduce((acc, n) => acc * 60 + n, 0);
}

function fmtRate(bits: number | null | undefined) {
  if (!bits) return "";
  return bits >= 1e6 ? `${(bits / 1e6).toFixed(1)} Mb/s` : `${Math.round(bits / 1e3)} kb/s`;
}

function fps(rate: string | null) {
  if (!rate) return "";
  const [n, d] = rate.split("/").map(Number);
  const v = d ? n / d : n;
  return isFinite(v) && v > 0 ? `${+v.toFixed(3)} fps` : "";
}

function saveSettings() {
  store.set("wm.settings", settings);
}

// ---------- FFmpeg ----------

async function detectFfmpeg() {
  const status = $("ffmpeg-status");
  status.textContent = "Looking for FFmpeg…";
  status.className = "pill";
  try {
    env = await invoke<Env>("detect_ffmpeg", { customPath: ffmpegPath || null });
    const ver = env.version.replace(/^ffmpeg version /, "").split(" ")[0];
    status.textContent = `FFmpeg ${ver}${env.hw ? ` · GPU: ${env.hw.kind}` : ""}`;
    status.className = "pill ok";
    $("ffmpeg-details").textContent = `Using ${env.tools.ffmpeg}. Hardware encoder: ${env.hw ? `${env.hw.h264}${env.hw.hevc ? ` / ${env.hw.hevc}` : ""}` : "none found"}. ${env.encoders.includes("libx264") ? "x264 available." : "No x264 in this build."}`;
    $("ffmpeg-panel").hidden = true;
    for (const it of items) if (it.status === "probing" || (!it.probe && it.status === "failed")) void probeItem(it);
  } catch (e) {
    env = null;
    status.textContent = "FFmpeg not found";
    status.className = "pill bad";
    $("ffmpeg-details").textContent = String(e);
    $("ffmpeg-panel").hidden = false;
  }
  renderQualityHint();
  renderAll();
}

// ---------- Inputs ----------

async function setLogo(path: string) {
  logoPath = path;
  store.set("wm.logo", path);
  renderLogo();
  schedulePreview();
  updateActions();
}

async function renderLogo() {
  const thumb = $<HTMLImageElement>("logo-thumb");
  const name = $("logo-name");
  const box = $("logo-box");
  if (!logoPath) {
    thumb.hidden = true;
    box.classList.add("empty");
    name.textContent = "PNG with transparency works best";
    return;
  }
  name.textContent = basename(logoPath);
  box.classList.remove("empty");
  try {
    thumb.src = await invoke<string>("read_image", { path: logoPath });
    thumb.hidden = false;
  } catch (e) {
    thumb.hidden = true;
    name.textContent = `${basename(logoPath)} (can't read: ${e})`;
  }
}

async function probeItem(it: Item) {
  if (!env) return;
  it.status = "probing";
  try {
    it.probe = await invoke<Probe>("probe_video", { path: it.path });
    it.status = "queued";
    it.error = undefined;
  } catch (e) {
    it.status = "failed";
    it.error = String(e);
  }
  renderQueue();
  if (it.id === selectedId) {
    renderSourceInfo();
    setupScrubber();
    schedulePreview();
  }
  updateActions();
}

function addVideos(paths: string[]) {
  for (const path of paths) {
    if (items.some((i) => i.path === path)) continue;
    const it: Item = { id: `job${nextId++}`, path, name: basename(path), status: "probing", percent: 0, notes: [] };
    items.push(it);
    if (!selectedId) selectedId = it.id;
    void probeItem(it);
  }
  renderQueue();
  updateActions();
}

function handlePaths(paths: string[]) {
  const images = paths.filter((p) => IMAGE_EXT.includes(ext(p)));
  const videos = paths.filter((p) => !IMAGE_EXT.includes(ext(p)));
  if (images.length) void setLogo(images[0]);
  if (videos.length) addVideos(videos);
}

// ---------- Queue ----------

function statusText(it: Item): string {
  switch (it.status) {
    case "probing": return "Reading…";
    case "queued": return "Ready";
    case "running": {
      const eta = it.eta != null ? ` · ${fmtTime(it.eta)} left` : "";
      const sp = it.speed ? ` · ${it.speed.toFixed(1)}x` : "";
      return `${it.percent.toFixed(0)}%${sp}${eta}`;
    }
    case "done": return "Done";
    case "failed": return "Failed";
    case "cancelled": return "Cancelled";
  }
}

function renderQueue() {
  const ul = $("queue");
  ul.replaceChildren();
  for (const it of items) {
    const p = it.probe;
    const meta = p
      ? `${p.rotation % 180 === 90 ? `${p.height}×${p.width}` : `${p.width}×${p.height}`} · ${p.videoCodec.toUpperCase()} · ${fmtTime(p.duration)}`
      : "";
    const li = el("li", { className: `item ${it.status}${it.id === selectedId ? " selected" : ""}` });
    li.onclick = () => {
      selectedId = it.id;
      renderQueue();
      renderSourceInfo();
      setupScrubber();
      schedulePreview();
    };
    const remove = el("button", { className: "icon", title: "Remove", textContent: "×", disabled: it.status === "running" });
    remove.onclick = (ev) => {
      ev.stopPropagation();
      items = items.filter((x) => x !== it);
      if (selectedId === it.id) selectedId = items[0]?.id ?? null;
      renderAll();
    };
    const head = el("div", { className: "item-head" }, el("span", { className: "item-name", title: it.path, textContent: it.name }), remove);
    const line = el("div", { className: "item-meta" }, el("span", { className: "muted", textContent: meta }), el("span", { className: `status ${it.status}`, textContent: statusText(it) }));
    li.append(head, line);

    if (it.status === "running" || it.status === "done") {
      const bar = el("div", { className: "bar" }, el("div", { className: "fill" }));
      (bar.firstChild as HTMLElement).style.width = `${it.status === "done" ? 100 : it.percent}%`;
      li.append(bar);
    }
    const actions = el("div", { className: "item-actions" });
    if (it.status === "done" && it.output) {
      const show = el("button", { className: "link", textContent: "Show in folder" });
      show.onclick = (ev) => {
        ev.stopPropagation();
        invoke("reveal_in_folder", { path: it.output }).catch((e) => alertInline(String(e)));
      };
      actions.append(el("span", { className: "muted small", textContent: basename(it.output) }), show);
    }
    if ((it.status === "failed" && it.probe) || it.status === "cancelled" || it.status === "done") {
      const retry = el("button", { className: "link", textContent: it.status === "done" ? "Run again" : "Retry" });
      retry.onclick = (ev) => {
        ev.stopPropagation();
        it.status = "queued";
        it.percent = 0;
        it.error = undefined;
        renderAll();
      };
      actions.append(retry);
    }
    if (actions.childElementCount) li.append(actions);

    if (it.notes.length) li.append(el("ul", { className: "notes" }, ...it.notes.map((n) => el("li", { textContent: n }))));
    if (it.error || it.command) {
      const details = el("details", { className: "log" });
      details.onclick = (ev) => ev.stopPropagation();
      details.append(el("summary", { textContent: it.error ? "Error details" : "FFmpeg command" }));
      if (it.error) details.append(el("pre", { textContent: it.error }));
      if (it.command) details.append(el("pre", { className: "cmd", textContent: it.command }));
      li.append(details);
    }
    ul.append(li);
  }
  $("drop-hint").hidden = items.length > 0;
  $("video-count").textContent = items.length ? `(${items.length})` : "";
}

function renderSourceInfo() {
  const it = items.find((i) => i.id === selectedId);
  const p = it?.probe;
  if (!p) {
    $("source-info").textContent = it?.error ?? "";
    return;
  }
  const parts = [
    `${p.videoCodec}${p.profile ? ` (${p.profile})` : ""}`,
    `${p.width}×${p.height}${p.rotation ? ` rotated ${p.rotation}°` : ""}`,
    fps(p.frameRate),
    p.pixFmt,
    fmtRate(p.videoBitRate ?? p.bitRate),
    p.colorPrimaries ? `color ${p.colorPrimaries}${p.colorTransfer ? `/${p.colorTransfer}` : ""}` : "",
    p.audioCodecs.length ? `audio ${p.audioCodecs.join(", ")}` : "no audio",
    p.subtitleCodecs.length ? `subs ${p.subtitleCodecs.join(", ")}` : "",
  ].filter(Boolean);
  $("source-info").textContent = parts.join(" · ");
}

function updateActions() {
  const ready = items.filter((i) => i.status === "queued").length;
  const start = $<HTMLButtonElement>("start");
  start.disabled = running || !env || !logoPath || ready === 0;
  start.textContent = running ? "Working…" : ready > 1 ? `Add watermark to ${ready} videos` : "Add watermark";
  $("cancel-all").hidden = !running;
  const done = items.filter((i) => i.status === "done").length;
  const failed = items.filter((i) => i.status === "failed").length;
  const bits = [];
  if (!env) bits.push("FFmpeg is needed.");
  else if (!logoPath) bits.push("Choose a logo.");
  else if (!items.length) bits.push("Add videos.");
  if (done) bits.push(`${done} done`);
  if (failed) bits.push(`${failed} failed`);
  $("summary").textContent = bits.join(" · ");
}

function renderAll() {
  renderQueue();
  renderSourceInfo();
  updateActions();
}

function alertInline(msg: string) {
  $("summary").textContent = msg;
}

async function startAll() {
  if (!logoPath || !env) return;
  running = true;
  cancelRequested = false;
  updateActions();
  for (const it of items) {
    if (cancelRequested) break;
    if (it.status !== "queued") continue;
    it.status = "running";
    it.percent = 0;
    it.eta = null;
    it.notes = [];
    it.command = undefined;
    renderQueue();
    try {
      it.output = await invoke<string>("start_job", { id: it.id, input: it.path, logo: logoPath, settings: currentSettings() });
      it.status = "done";
      it.percent = 100;
    } catch (e) {
      const msg = String(e);
      if (msg === "Cancelled") it.status = "cancelled";
      else {
        it.status = "failed";
        it.error = msg;
      }
    }
    renderQueue();
    updateActions();
  }
  running = false;
  renderAll();
}

async function cancelAll() {
  cancelRequested = true;
  for (const it of items) if (it.status === "running") await invoke("cancel_job", { id: it.id });
}

// ---------- Settings UI ----------

function currentSettings(): Settings {
  return { ...settings };
}

function renderSettings() {
  const grid = $("anchor-grid");
  grid.replaceChildren();
  const anchors: Anchor[] = ["top-left", "top-center", "top-right", "center-left", "center", "center-right", "bottom-left", "bottom-center", "bottom-right"];
  for (const a of anchors) {
    const b = el("button", { className: `anchor${settings.anchor === a ? " on" : ""}`, title: a.replace("-", " ") }, el("span"));
    b.onclick = () => {
      settings.anchor = a;
      changed();
    };
    grid.append(b);
  }
  const setRange = (id: string, value: number, outId: string, text: string) => {
    $<HTMLInputElement>(id).value = String(value);
    $(outId).textContent = text;
  };
  setRange("scale", settings.scalePct, "scale-out", `${settings.scalePct}%`);
  setRange("opacity", Math.round(settings.opacity * 100), "opacity-out", `${Math.round(settings.opacity * 100)}%`);
  setRange("margin-x", settings.marginXPct, "mx-out", `${settings.marginXPct}%`);
  setRange("margin-y", settings.marginYPct, "my-out", `${settings.marginYPct}%`);

  const useRange = settings.start != null || settings.end != null;
  $<HTMLInputElement>("use-range").checked = useRange || !$("range-fields").hidden;
  $("range-fields").hidden = !$<HTMLInputElement>("use-range").checked;
  const startEl = $<HTMLInputElement>("start");
  const endEl = $<HTMLInputElement>("end");
  if (document.activeElement !== startEl) startEl.value = settings.start != null ? fmtTime(settings.start) : "";
  if (document.activeElement !== endEl) endEl.value = settings.end != null ? fmtTime(settings.end) : "";

  $<HTMLSelectElement>("quality").value = settings.quality;
  $<HTMLSelectElement>("format").value = settings.outputFormat;
  $("out-dir").textContent = settings.outputDir ?? "Next to each video";
  $("out-dir").title = settings.outputDir ?? "";
  $("reset-out").hidden = !settings.outputDir;
  const suffixEl = $<HTMLInputElement>("suffix");
  if (document.activeElement !== suffixEl) suffixEl.value = settings.suffix;
  $("suffix-example").textContent = settings.suffix || "_wm";
  renderQualityHint();
}

function renderQualityHint() {
  const hints: Record<Quality, string> = {
    "visually-lossless": "Same codec as the source at very high quality (x264 CRF 17 / x265 CRF 18). Looks identical; audio and metadata are copied untouched.",
    lossless: "Every pixel outside the logo stays bit-exact. Files are 5–20× larger and may not play in QuickTime or browsers.",
    fast: env?.hw
      ? `Uses your GPU (${env.hw.kind}). Much faster; files are a bit larger for the same quality.`
      : "No working GPU encoder found, so this uses a fast software preset instead.",
  };
  $("quality-hint").textContent = hints[settings.quality];
}

function changed(opts: { preview?: boolean } = {}) {
  saveSettings();
  renderSettings();
  if (opts.preview !== false) schedulePreview();
}

function bindSettings() {
  const num = (id: string) => Number($<HTMLInputElement>(id).value);
  $("scale").oninput = () => { settings.scalePct = num("scale"); changed(); };
  $("opacity").oninput = () => { settings.opacity = num("opacity") / 100; changed(); };
  $("margin-x").oninput = () => { settings.marginXPct = num("margin-x"); changed(); };
  $("margin-y").oninput = () => { settings.marginYPct = num("margin-y"); changed(); };
  $("use-range").onchange = () => {
    const on = $<HTMLInputElement>("use-range").checked;
    $("range-fields").hidden = !on;
    if (!on) {
      settings.start = null;
      settings.end = null;
    }
    changed();
  };
  const timeInput = (id: "start" | "end") => {
    const input = $<HTMLInputElement>(id);
    input.oninput = () => {
      const v = parseTime(input.value);
      input.classList.toggle("invalid", v !== null && isNaN(v));
      if (v === null || !isNaN(v)) {
        settings[id] = v;
        saveSettings();
        schedulePreview();
      }
    };
    input.onblur = () => renderSettings();
  };
  timeInput("start");
  timeInput("end");
  $("quality").onchange = () => { settings.quality = $<HTMLSelectElement>("quality").value as Quality; changed({ preview: false }); };
  $("format").onchange = () => { settings.outputFormat = $<HTMLSelectElement>("format").value as OutputFormat; changed({ preview: false }); };
  $("suffix").oninput = () => {
    settings.suffix = $<HTMLInputElement>("suffix").value.replace(/[\\/]/g, "");
    saveSettings();
    $("suffix-example").textContent = settings.suffix || "_wm";
  };
  $("pick-out").onclick = async () => {
    const dir = await open({ directory: true, title: "Save watermarked videos to" });
    if (typeof dir === "string") {
      settings.outputDir = dir;
      changed({ preview: false });
    }
  };
  $("reset-out").onclick = () => { settings.outputDir = null; changed({ preview: false }); };

  // Presets
  const renderPresets = () => {
    const sel = $<HTMLSelectElement>("preset-select");
    sel.replaceChildren(el("option", { value: "", textContent: "Load a preset…" }), ...Object.keys(presets).sort().map((n) => el("option", { value: n, textContent: n })));
  };
  renderPresets();
  $("preset-select").onchange = () => {
    const name = $<HTMLSelectElement>("preset-select").value;
    if (presets[name]) {
      settings = { ...DEFAULTS, ...presets[name] };
      $<HTMLInputElement>("preset-name").value = name;
      $("range-fields").hidden = settings.start == null && settings.end == null;
      changed();
    }
  };
  $("preset-save").onclick = () => {
    const name = $<HTMLInputElement>("preset-name").value.trim();
    if (!name) return;
    presets[name] = { ...settings };
    store.set("wm.presets", presets);
    renderPresets();
    $<HTMLSelectElement>("preset-select").value = name;
  };
  $("preset-delete").onclick = () => {
    const name = $<HTMLSelectElement>("preset-select").value;
    if (!name) return;
    delete presets[name];
    store.set("wm.presets", presets);
    renderPresets();
  };
}

// ---------- Preview ----------

let previewTimer: number | undefined;
let previewSeq = 0;

function setupScrubber() {
  const it = items.find((i) => i.id === selectedId);
  const slider = $<HTMLInputElement>("preview-time");
  const dur = it?.probe?.duration ?? 0;
  slider.max = String(Math.max(0, dur));
  slider.disabled = !dur;
  if (Number(slider.value) > dur) slider.value = String(Math.min(dur / 2, 1));
  $("preview-time-label").textContent = fmtTime(Number(slider.value));
}

function schedulePreview() {
  window.clearTimeout(previewTimer);
  previewTimer = window.setTimeout(renderPreview, 250);
}

async function renderPreview() {
  const it = items.find((i) => i.id === selectedId);
  const img = $<HTMLImageElement>("preview-img");
  const msg = $("preview-msg");
  if (!env || !it?.probe || !logoPath) {
    img.hidden = true;
    msg.hidden = false;
    msg.textContent = !env ? "FFmpeg is needed for previews" : !logoPath ? "Choose a logo to see a preview" : "Add a video to see a preview";
    return;
  }
  const seq = ++previewSeq;
  $("preview-spinner").hidden = false;
  try {
    const url = await invoke<string>("render_preview", {
      input: it.path,
      logo: logoPath,
      settings: currentSettings(),
      time: Number($<HTMLInputElement>("preview-time").value),
    });
    if (seq !== previewSeq) return;
    img.src = url;
    img.hidden = false;
    msg.hidden = true;
  } catch (e) {
    if (seq !== previewSeq) return;
    img.hidden = true;
    msg.hidden = false;
    msg.textContent = `Preview failed: ${e}`;
  } finally {
    if (seq === previewSeq) $("preview-spinner").hidden = true;
  }
}

// ---------- Wiring ----------

async function init() {
  renderSettings();
  bindSettings();
  void renderLogo();

  $("pick-logo").onclick = async () => {
    const f = await open({ multiple: false, title: "Choose a logo", filters: [{ name: "Images", extensions: IMAGE_EXT }] });
    if (typeof f === "string") void setLogo(f);
  };
  $("pick-videos").onclick = async () => {
    const f = await open({ multiple: true, title: "Add videos", filters: [{ name: "Videos", extensions: VIDEO_EXT }, { name: "All files", extensions: ["*"] }] });
    if (Array.isArray(f)) addVideos(f);
    else if (typeof f === "string") addVideos([f]);
  };
  $("clear-done").onclick = () => {
    items = items.filter((i) => i.status !== "done");
    if (!items.some((i) => i.id === selectedId)) selectedId = items[0]?.id ?? null;
    renderAll();
  };
  $("start").onclick = () => void startAll();
  $("cancel-all").onclick = () => void cancelAll();
  $("settings-btn").onclick = () => {
    $("ffmpeg-panel").hidden = !$("ffmpeg-panel").hidden;
  };
  $<HTMLInputElement>("ffmpeg-path").value = ffmpegPath;
  $("ffmpeg-apply").onclick = () => {
    ffmpegPath = $<HTMLInputElement>("ffmpeg-path").value.trim();
    store.set("wm.ffmpegPath", ffmpegPath);
    void detectFfmpeg();
  };
  const slider = $<HTMLInputElement>("preview-time");
  slider.oninput = () => {
    $("preview-time-label").textContent = fmtTime(Number(slider.value));
    schedulePreview();
  };

  await listen<{ id: string; output: string; encoder: string; notes: string[]; command: string }>("job-started", (e) => {
    const it = items.find((i) => i.id === e.payload.id);
    if (!it) return;
    it.notes = e.payload.notes;
    it.command = e.payload.command;
    it.encoder = e.payload.encoder;
    renderQueue();
  });
  await listen<{ id: string; percent: number; speed: number | null; eta: number | null; done: boolean }>("job-progress", (e) => {
    const it = items.find((i) => i.id === e.payload.id);
    if (!it || it.status !== "running") return;
    it.percent = e.payload.percent;
    it.speed = e.payload.speed;
    it.eta = e.payload.eta;
    renderQueue();
  });

  await getCurrentWebview().onDragDropEvent((e) => {
    const t = e.payload.type;
    document.body.classList.toggle("dragging", t === "enter" || t === "over");
    if (t === "drop") handlePaths(e.payload.paths);
  });

  await detectFfmpeg();
}

window.addEventListener("DOMContentLoaded", () => void init());
