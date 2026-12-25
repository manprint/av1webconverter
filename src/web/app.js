"use strict";

// Stato locale: i job arrivano dal backend e vengono aggiornati via SSE.
const store = {
  jobs: new Map(),
  defaults: null,
  expanded: new Set(),
  editors: new Map(), // job_id -> nodo dell'editor aperto, con i valori non salvati
  uploads: new Map(), // job_id -> testo di avanzamento del caricamento
  selection: new Map(), // job_id -> Set(file_id)
  logTarget: null, // { jobId, fileId }
  drag: null, // { jobId, fileId } della riga trascinata
  renderPending: false, // rendering rimandato alla fine del trascinamento
  section: localStorage.getItem("section") === "h264" ? "h264" : "av1",
};

const PARAM_FIELDS = [
  {
    key: "mode",
    label: "Modalità",
    type: "select",
    options: [
      ["crf", "Qualità costante (CRF)"],
      ["target_size", "Dimensione target (VBR 2 passaggi)"],
      ["vmaf_analysis", "Analisi VMAF + Qualità Costante"],
    ],
  },
  {
    key: "crf",
    label: "CRF",
    type: "number",
    min: 0,
    max: 63,
    modes: ["crf", "vmaf_analysis"],
  },
  {
    key: "vmaf_segments",
    label: "VMAF Segments",
    type: "number",
    min: 1,
    max: 10,
    modes: ["vmaf_analysis"],
  },
  {
    key: "crf_test_steps",
    label: "CRF Test Steps",
    type: "number",
    min: 1,
    max: 10,
    modes: ["vmaf_analysis"],
  },
  {
    key: "vmaf_target",
    label: "VMAF Target",
    type: "number",
    min: 0,
    max: 100,
    step: 0.5,
    modes: ["vmaf_analysis"],
  },
  {
    key: "vmaf_segment_duration_seconds",
    label: "Durata segmento VMAF (s)",
    type: "number",
    min: 1,
    max: 300,
    step: 0.5,
    modes: ["vmaf_analysis"],
  },
  { key: "target_size_mb", label: "Dimensione target (MB)", type: "number", min: 1, step: 1, mode: "target_size" },
  { key: "size_margin_percent", label: "Margine overhead (%)", type: "number", min: 0, max: 50, step: 0.1, mode: "target_size" },
  { key: "preset", label: "Preset", type: "number", min: 0, max: 13 },
  {
    key: "scale_height",
    label: "Altezza massima",
    type: "select",
    numeric: true,
    options: [
      ["0", "Dimensione originale"],
      ["144", "144px"],
      ["240", "240px"],
      ["320", "320px"],
      ["480", "480px"],
      ["720", "720px"],
      ["1080", "1080px"],
      ["1440", "1440px"],
      ["2160", "2160px"],
    ],
    dynamicOptionLabel: (value) => `${value}px`,
  },
  { key: "audio_bitrate", label: "Bitrate audio", type: "text" },
  {
    key: "svtav1_params",
    label: "svtav1-params",
    type: "text",
    modes: ["crf", "vmaf_analysis"],
  },
  {
    key: "sharpness",
    label: "Sharpness",
    type: "number",
    min: -7,
    max: 7,
    step: 1,
    hint: "Da -7 a 7, default 0 (neutro). Positivo aumenta la nitidezza, negativo la riduce.",
  },
  {
    key: "luminance_qp_bias",
    label: "Luminance-based QP bias",
    type: "number",
    min: 0,
    max: 100,
    step: 1,
    modes: ["crf", "vmaf_analysis"],
    hint: "Da 0 a 100, default 0. Più bitrate alle scene scure; ha effetto solo in CRF.",
  },
  { key: "pixel_format", label: "Formato pixel", type: "text" },
  { key: "keyint_seconds", label: "Keyframe ogni (secondi)", type: "number", min: 0, max: 60, step: 0.5 },
  { key: "keyint", label: "Keyframe ogni (frame)", type: "number", min: 1, max: 3000 },
  { key: "cpus", label: "Thread ffmpeg", type: "number", min: 1, max: 256, placeholder: "automatico" },
  { key: "progress_interval", label: "Aggiornamento progresso (s)", type: "number", min: 0.5, step: 0.5 },
  { key: "measure_vmaf", label: "Misura VMAF dopo la conversione", type: "checkbox" },
  { key: "vmaf_model", label: "Modello VMAF", type: "text" },
  { key: "overwrite", label: "Sovrascrivi gli output già presenti", type: "checkbox" },
];

const HEIGHT_OPTIONS = ["144", "240", "320", "360", "480", "540", "576", "720", "1080", "1440", "2160"];

// Campi della sezione H264: gli stessi della sezione CONFIG di convert_h264.sh.
// Nel DOM il nome è `h264_<chiave>` per non collidere con i campi AV1.
/** Suffisso dell'output, come `is_safe_output_suffix`; il trattino con escape serve al flag `v` dei browser. */
const SUFFIX_PATTERN = "[A-Za-z0-9._\\-]*";

const H264_FIELDS = [
  {
    key: "suffix",
    label: "Suffisso",
    type: "text",
    pattern: SUFFIX_PATTERN,
    allowEmpty: true,
    hint: "Aggiunto al nome del file prima dell'estensione.",
  },
  {
    key: "container",
    label: "Contenitore",
    type: "select",
    options: [
      ["mp4", "MP4"],
      ["mkv", "MKV"],
    ],
  },
  { key: "crf", label: "CRF", type: "number", min: 0, max: 51, hint: "18 = alta, 23 = media, 28 = bassa qualità." },
  {
    key: "preset",
    label: "Preset",
    type: "select",
    options: ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow", "placebo"].map(
      (value) => [value, value],
    ),
  },
  { key: "gop", label: "GOP (-g)", type: "number", min: 1, max: 3000, hint: "Distanza massima fra keyframe, in frame." },
  { key: "keyint_min", label: "Keyint min", type: "number", min: 1, max: 3000 },
  {
    key: "aq_mode",
    label: "AQ mode",
    type: "select",
    numeric: true,
    options: [
      ["0", "0 — disattivo"],
      ["1", "1 — variance"],
      ["2", "2 — auto-variance"],
      ["3", "3 — auto-variance + bias scuri"],
    ],
  },
  {
    key: "aq_strength",
    label: "Forza AQ",
    type: "number",
    min: 0,
    max: 3,
    step: 0.05,
    hint: "Default <code>0.7</code>; quello di x264 è 1.",
  },
  {
    key: "profile",
    label: "Profilo",
    type: "select",
    options: ["baseline", "main", "high", "high10", "high422", "high444"].map((value) => [value, value]),
  },
  {
    key: "level",
    label: "Livello",
    type: "select",
    options: ["auto", "1", "1b", "1.1", "1.2", "1.3", "2", "2.1", "2.2", "3", "3.1", "3.2", "4", "4.1", "4.2", "5", "5.1", "5.2", "6", "6.1", "6.2"].map(
      (value) => [value, value],
    ),
    hint: "auto = in base a risoluzione e frame rate. 3.1 = fino a 720p30; 4 = 1080p.",
  },
  { key: "pix_fmt", label: "Formato pixel", type: "text" },
  {
    key: "auto_height",
    label: "Altezza automatica",
    type: "select",
    numeric: true,
    options: [["0", "Disattiva"], ...HEIGHT_OPTIONS.map((value) => [value, `${value}px`])],
    dynamicOptionLabel: (value) => `${value}px`,
    hint: "Se il sorgente è più alto scende a questa altezza (aspetto mantenuto).",
  },
  {
    key: "scale",
    label: "Scala manuale",
    type: "text",
    allowEmpty: true,
    placeholder: "es. scale=-2:360",
    hint: "Filtro di scala; se compilato vince sull'altezza automatica.",
  },
  {
    key: "denoise",
    label: "Denoise",
    type: "text",
    allowEmpty: true,
    placeholder: "vuoto = disattivo (default)",
    hint: "Solo per sorgenti con molta grana, es. <code>hqdn3d=1:1:4:4</code>: sugli altri costa qualità.",
  },
  {
    key: "x264_extra",
    label: "Opzioni x264 extra",
    type: "text",
    allowEmpty: true,
    placeholder: "es. -tune film",
    hint: "Coppie <code>-opzione valore</code>.",
  },
  {
    key: "audio_codec",
    label: "Codec audio",
    type: "select",
    options: [
      ["libopus", "Opus (libopus)"],
      ["aac", "AAC"],
    ],
  },
  { key: "audio_bitrate", label: "Bitrate audio", type: "text", placeholder: "48k" },
  {
    key: "audio_channels",
    label: "Canali audio",
    type: "select",
    numeric: true,
    options: [
      ["1", "1 — mono"],
      ["2", "2 — stereo"],
    ],
  },
  {
    key: "audio_sample_rate",
    label: "Frequenza audio",
    type: "select",
    numeric: true,
    options: ["48000", "44100", "32000", "24000", "22050", "16000", "12000", "8000"].map((value) => [value, `${value} Hz`]),
    hint: "Opus supporta solo 48000 e sottomultipli.",
  },
  { key: "threads", label: "Thread ffmpeg", type: "number", min: 0, max: 256, hint: "0 = automatico (tutti i core)." },
  { key: "faststart", label: "Faststart (moov all'inizio, solo MP4)", type: "checkbox" },
  { key: "keep_metadata", label: "Copia metadati e capitoli", type: "checkbox" },
  { key: "overwrite", label: "Sovrascrivi gli output già presenti", type: "checkbox" },
];

const SECTION_LABEL = { av1: "AV1", h264: "H264" };

/** I job creati prima della sezione H264 non hanno `codec`: sono AV1. */
function codecOf(job) {
  return job.params?.codec === "h264" ? "h264" : "av1";
}

const JOB_STATUS_LABEL = {
  pending: "in attesa",
  running: "in corso",
  completed: "completato",
  failed: "con errori",
  stopped: "interrotto",
};

/** Un job in attesa con file già elaborati è da completare, non ancora da avviare. */
function jobStatusLabel(job) {
  const counts = job.counts ?? {};
  const elaborati =
    (counts.completed ?? 0) + (counts.skipped ?? 0) + (counts.failed ?? 0) + (counts.cancelled ?? 0);
  if (job.status === "pending" && elaborati > 0) return "da completare";
  return JOB_STATUS_LABEL[job.status] ?? job.status;
}

const FILE_STATUS_LABEL = {
  pending: "in attesa",
  running: "in conversione",
  completed: "convertito",
  skipped: "saltato",
  failed: "errore",
  cancelled: "annullato",
};

// -- utilità ---------------------------------------------------------------

function element(id) {
  return document.getElementById(id);
}

function formatSize(bytes) {
  if (bytes === null || bytes === undefined) return "—";
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(2)} GB`;
  if (bytes >= 1e6) return `${(bytes / 1e6).toFixed(2)} MB`;
  if (bytes >= 1e3) return `${(bytes / 1e3).toFixed(1)} kB`;
  return `${bytes} B`;
}

function formatClock(seconds) {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds) || seconds < 0) {
    return "--:--:--";
  }
  const total = Math.floor(seconds);
  const pad = (value) => String(value).padStart(2, "0");
  return `${pad(Math.floor(total / 3600))}:${pad(Math.floor(total / 60) % 60)}:${pad(total % 60)}`;
}

function formatDateTime(value) {
  if (!value) return "—";
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? "—" : date.toLocaleString("it-IT");
}

function toast(message, kind = "info") {
  const node = document.createElement("div");
  node.className = `toast ${kind}`;
  node.textContent = message;
  element("toasts").appendChild(node);
  setTimeout(() => node.remove(), kind === "error" ? 8000 : 4000);
}

async function api(path, options = {}) {
  const response = await fetch(path, {
    headers: options.body instanceof FormData ? {} : { "Content-Type": "application/json" },
    ...options,
  });
  if (!response.ok) {
    let message = `errore HTTP ${response.status}`;
    try {
      const body = await response.json();
      if (body && body.error) message = body.error;
    } catch (_) {
      /* corpo non JSON: si tiene il messaggio generico */
    }
    throw new Error(message);
  }
  if (response.status === 204) return null;
  const text = await response.text();
  return text ? JSON.parse(text) : null;
}

// -- parametri -------------------------------------------------------------

function paramsFromDefaults() {
  return store.defaults ? { ...store.defaults.params } : {};
}

/** Legge i campi di un contenitore e produce l'oggetto dei parametri. */
function readParams(root) {
  const params = {};
  for (const field of PARAM_FIELDS) {
    const input = root.querySelector(`[name="${field.key}"]`);
    if (!input) continue;
    if (field.type === "checkbox") {
      params[field.key] = input.checked;
    } else if (field.type === "number" || field.numeric) {
      // I select numerici devono partire come numero: serde rifiuta "480" per un u32.
      params[field.key] = input.value === "" ? null : Number(input.value);
    } else {
      params[field.key] = input.value;
    }
  }
  const suffix = root.querySelector('[name="suffix"]');
  if (suffix) params.suffix = suffix.value;
  // I campi opzionali vuoti restano nulli; gli altri tornano al default.
  const fallback = paramsFromDefaults();
  for (const field of PARAM_FIELDS) {
    if (field.key === "cpus" || field.key === "target_size_mb") continue;
    if (params[field.key] === null || params[field.key] === "") {
      params[field.key] = fallback[field.key];
    }
  }
  if (params.mode !== "target_size") params.target_size_mb = null;
  return params;
}

/** Conserva un valore fuori dalle scelte fisse aggiungendo un'opzione dedicata. */
function ensureOption(select, value, label) {
  if (value === null || value === undefined || select.tagName !== "SELECT") return;
  const wanted = String(value);
  if ([...select.options].some((option) => option.value === wanted)) return;
  const option = document.createElement("option");
  option.value = wanted;
  option.textContent = label(value);
  // Inserimento in ordine numerico, così la tendina resta leggibile.
  const next = [...select.options].find((existing) => Number(existing.value) > Number(wanted));
  select.insertBefore(option, next ?? null);
}

function writeParams(root, params) {
  for (const field of PARAM_FIELDS) {
    const input = root.querySelector(`[name="${field.key}"]`);
    if (!input) continue;
    const value = params[field.key];
    if (field.type === "checkbox") {
      input.checked = Boolean(value);
    } else {
      if (field.dynamicOptionLabel) ensureOption(input, value, field.dynamicOptionLabel);
      input.value = value === null || value === undefined ? "" : value;
    }
  }
  const suffix = root.querySelector('[name="suffix"]');
  if (suffix) suffix.value = params.suffix ?? "";
  applyModeVisibility(root);
}

/** Nodo `.field` per la definizione di un campo, con il nome DOM indicato. */
function fieldNode(field, name) {
  const node = document.createElement("div");
  node.className = ["field", field.type === "checkbox" ? "checkbox" : "", field.key === "mode" ? "mode-field" : ""]
    .filter(Boolean)
    .join(" ");
  if (field.type === "select") {
    const options = field.options
      .map(([value, label]) => `<option value="${value}">${label}</option>`)
      .join("");
    node.innerHTML = `<label>${field.label}</label><select name="${name}">${options}</select>`;
  } else if (field.type === "checkbox") {
    node.innerHTML = `<label><input type="checkbox" name="${name}" /> ${field.label}</label>`;
  } else {
    const attributes = [
      field.min !== undefined ? `min="${field.min}"` : "",
      field.max !== undefined ? `max="${field.max}"` : "",
      field.step !== undefined ? `step="${field.step}"` : "",
      field.placeholder ? `placeholder="${field.placeholder}"` : "",
      field.pattern ? `pattern="${field.pattern}"` : "",
    ]
      .filter(Boolean)
      .join(" ");
    node.innerHTML = `<label>${field.label}</label><input type="${field.type}" name="${name}" ${attributes} />`;
  }
  if (field.hint) {
    node.insertAdjacentHTML("beforeend", `<small>${field.hint}</small>`);
  }
  return node;
}

function fillH264Grid(grid) {
  for (const field of H264_FIELDS) {
    grid.appendChild(fieldNode(field, `h264_${field.key}`));
  }
}

/** Legge i campi H264 di un contenitore; i vuoti non ammessi tornano al default. */
function readH264(root) {
  const fallback = store.defaults?.params?.h264 ?? {};
  const h264 = {};
  for (const field of H264_FIELDS) {
    const input = root.querySelector(`[name="h264_${field.key}"]`);
    if (!input) continue;
    let value;
    if (field.type === "checkbox") value = input.checked;
    else if (field.type === "number" || field.numeric) value = input.value === "" ? null : Number(input.value);
    else value = input.value.trim();
    if ((value === null || value === "") && !field.allowEmpty) value = fallback[field.key];
    h264[field.key] = value;
  }
  return h264;
}

function writeH264(root, h264) {
  for (const field of H264_FIELDS) {
    const input = root.querySelector(`[name="h264_${field.key}"]`);
    if (!input) continue;
    const value = h264?.[field.key];
    if (field.type === "checkbox") {
      input.checked = Boolean(value);
    } else {
      if (field.dynamicOptionLabel) ensureOption(input, value, field.dynamicOptionLabel);
      input.value = value === null || value === undefined ? "" : value;
    }
  }
}

/** Mostra solo i campi pertinenti alla modalità selezionata. */
function applyModeVisibility(root) {
  const mode = root.querySelector('[name="mode"]')?.value ?? "crf";
  root.querySelectorAll("[data-mode]").forEach((node) => {
    const modes = node.dataset.mode.split(/\s+/).filter(Boolean);
    node.classList.toggle("hidden", !modes.includes(mode));
  });
  disableHiddenFields(root);
}

/**
 * Un campo nascosto non valido bloccherebbe l'invio del form senza alcun
 * messaggio: il browser non può mostrarlo. Disabilitato, non viene controllato;
 * il suo valore resta leggibile.
 */
function disableHiddenFields(root) {
  root.querySelectorAll("input, select").forEach((input) => {
    input.disabled = input.closest("[data-codec].hidden, [data-mode].hidden") !== null;
  });
}

/** Editor dei parametri di un job H264: simultanee più i campi dello script. */
function buildH264Editor(job) {
  const wrapper = document.createElement("div");
  wrapper.innerHTML = `
    <div class="grid"></div>
    <div class="actions" style="margin-top:0.9rem">
      <button type="button" class="button primary" data-action="save-params">Salva parametri</button>
      <button type="button" class="button" data-action="cancel-params">Annulla</button>
    </div>`;
  const grid = wrapper.querySelector(".grid");
  const concurrency = document.createElement("div");
  concurrency.className = "field";
  concurrency.innerHTML = `
    <label>Conversioni simultanee</label>
    <input type="number" name="concurrency" min="1" max="64" value="${job.concurrency}" />
    <small>1 = i file vengono convertiti in sequenza.</small>`;
  grid.appendChild(concurrency);
  fillH264Grid(grid);
  writeH264(wrapper, job.params.h264);
  return wrapper;
}

/** Costruisce l'editor dei parametri di un job già esistente. */
function buildParamsEditor(job) {
  if (codecOf(job) === "h264") return buildH264Editor(job);
  const wrapper = document.createElement("div");
  wrapper.innerHTML = `
    <div class="grid"></div>
    <div class="actions" style="margin-top:0.9rem">
      <button type="button" class="button primary" data-action="save-params">Salva parametri</button>
      <button type="button" class="button" data-action="cancel-params">Annulla</button>
    </div>`;
  const grid = wrapper.querySelector(".grid");

  const concurrency = document.createElement("div");
  concurrency.className = "field";
  concurrency.innerHTML = `
    <label>Conversioni simultanee</label>
    <input type="number" name="concurrency" min="1" max="64" value="${job.concurrency}" />
    <small>1 = i file vengono convertiti in sequenza.</small>`;
  grid.appendChild(concurrency);

  const suffix = document.createElement("div");
  suffix.className = "field";
  suffix.innerHTML = `
    <label>Suffisso</label>
    <input type="text" name="suffix" maxlength="128" pattern="${SUFFIX_PATTERN}" />
    <small>Aggiunto al nome del file prima di <code>.mp4</code>.</small>`;
  grid.appendChild(suffix);

  for (const field of PARAM_FIELDS) {
    const node = fieldNode(field, field.key);
    const modes = field.modes ?? (field.mode ? [field.mode] : []);
    if (modes.length) node.dataset.mode = modes.join(" ");
    grid.appendChild(node);
  }

  writeParams(wrapper, job.params);
  wrapper.querySelector('[name="mode"]').addEventListener("change", () => applyModeVisibility(wrapper));
  return wrapper;
}

// -- rendering -------------------------------------------------------------

function selectionFor(jobId) {
  if (!store.selection.has(jobId)) store.selection.set(jobId, new Set());
  return store.selection.get(jobId);
}

function render() {
  // Ricostruire le righe interromperebbe un trascinamento in corso.
  if (store.drag) {
    store.renderPending = true;
    return;
  }
  const container = element("jobs");
  const restoreFocus = captureEditorFocus();
  const all = [...store.jobs.values()];
  for (const section of Object.keys(SECTION_LABEL)) {
    const count = all.filter((job) => codecOf(job) === section).length;
    document.querySelector(`[data-count="${section}"]`).textContent = count ? `(${count})` : "";
  }
  // Ogni sezione mostra solo i propri job.
  const jobs = all
    .filter((job) => codecOf(job) === store.section)
    .sort((left, right) => new Date(right.created_at) - new Date(left.created_at));
  const empty = element("empty-state");
  empty.textContent = `Nessun job ${SECTION_LABEL[store.section]}. Crea il primo job per iniziare.`;
  empty.classList.toggle("hidden", jobs.length > 0);

  container.replaceChildren();
  for (const job of jobs) {
    container.appendChild(renderJob(job));
  }
  restoreFocus();
}

/** L'editor aperto viene riagganciato al nuovo DOM e perderebbe fuoco e cursore. */
function captureEditorFocus() {
  const active = document.activeElement;
  if (!active?.closest?.('[data-field="params-editor"]')) return () => {};
  const { selectionStart, selectionEnd } = active;
  return () => {
    if (!active.isConnected) return;
    active.focus({ preventScroll: true });
    // I campi numerici e le tendine non hanno una selezione di testo.
    if (typeof selectionStart === "number") active.setSelectionRange(selectionStart, selectionEnd);
  };
}

function renderJob(job) {
  const node = element("job-template").content.firstElementChild.cloneNode(true);
  node.dataset.jobId = job.id;

  node.querySelector('[data-field="name"]').textContent = job.name;
  const status = node.querySelector('[data-field="status"]');
  status.textContent = jobStatusLabel(job);
  status.className = `badge badge-${job.status}`;

  const percent = job.overall_progress ?? 0;
  node.querySelector('[data-field="overall-bar"]').style.width = `${percent}%`;
  node.querySelector('[data-field="overall-value"]').textContent = `${percent.toFixed(1)}%`;

  const counts = job.counts ?? {};
  node.querySelector('[data-field="meta"]').textContent = [
    `${counts.total ?? 0} file`,
    `${counts.completed ?? 0} convertiti`,
    counts.skipped ? `${counts.skipped} saltati` : null,
    counts.failed ? `${counts.failed} falliti` : null,
    counts.cancelled ? `${counts.cancelled} annullati` : null,
    `simultanee: ${job.concurrency}`,
    ...paramsSummary(job),
    `creato ${formatDateTime(job.created_at)}`,
  ]
    .filter(Boolean)
    .join(" · ");

  const error = node.querySelector('[data-field="error"]');
  if (job.error) {
    error.textContent = job.error;
    error.classList.remove("hidden");
  }

  const running = job.status === "running";
  const hasPending = (counts.pending ?? 0) > 0;
  const downloadable = job.files.some(isDownloadable);
  node.querySelector('[data-action="start"]').disabled = running || !hasPending;
  node.querySelector('[data-action="stop"]').disabled = !running;
  node.querySelector('[data-action="download-all"]').disabled = !downloadable;

  const body = node.querySelector('[data-field="body"]');
  body.classList.toggle("hidden", !store.expanded.has(job.id));

  const editor = node.querySelector('[data-field="params-editor"]');
  const openEditor = store.editors.get(job.id);
  if (openEditor) {
    // Lo stesso nodo passa da un rendering all'altro: gli aggiornamenti degli
    // altri file e job non cancellano i valori che si stanno scrivendo.
    editor.replaceChildren(openEditor);
    editor.classList.remove("hidden");
  }
  node.querySelector('[data-field="upload-status"]').textContent = store.uploads.get(job.id) ?? "";

  const selection = selectionFor(job.id);
  const selectable = job.files.filter(isDownloadable);
  // Un file rimosso o tornato in coda non è più selezionabile.
  for (const fileId of [...selection]) {
    if (!selectable.some((file) => file.id === fileId)) selection.delete(fileId);
  }
  const selectAll = node.querySelector('[data-action="select-all"]');
  selectAll.disabled = selectable.length === 0;
  selectAll.checked = selectable.length > 0 && selection.size === selectable.length;
  selectAll.indeterminate = selection.size > 0 && selection.size < selectable.length;
  node.querySelector('[data-action="download-selection"]').disabled = selection.size === 0;
  node.querySelector('[data-field="files"]').replaceChildren(
    ...job.files.map((file, index) => renderFileRow(job, file, index)),
  );
  return node;
}

/** Riassunto dei parametri principali nella riga dei metadati del job. */
function paramsSummary(job) {
  const params = job.params;
  if (codecOf(job) === "h264") {
    const h264 = params.h264 ?? {};
    return [
      `H.264 CRF ${h264.crf} · preset ${h264.preset}`,
      h264.scale
        ? `scala ${h264.scale}`
        : h264.auto_height
          ? `altezza max ${h264.auto_height}px`
          : "dimensione originale",
      `${h264.audio_codec}@${h264.audio_bitrate}`,
      String(h264.container ?? "mp4").toUpperCase(),
    ];
  }
  return [
    params.mode === "target_size"
      ? `target ${params.target_size_mb ?? "?"} MB · preset ${params.preset}`
      : `CRF ${params.crf} · preset ${params.preset}`,
    params.scale_height === 0 ? "dimensione originale" : `altezza ${params.scale_height}px`,
  ];
}

function renderFileRow(job, file, index) {
  const row = document.createElement("tr");
  row.dataset.fileId = file.id;

  const selectable = isDownloadable(file);
  const checked = selectionFor(job.id).has(file.id);
  const progress = file.progress ?? {};
  const passLabel =
    progress.total_passes > 1 ? ` · passaggio ${progress.pass}/${progress.total_passes}` : "";
  // L'ordine dell'elenco è quello di conversione: si cambia solo a job fermo.
  const canReorder = job.status !== "running";
  row.draggable = canReorder;
  row.classList.toggle("reorderable", canReorder);

  row.innerHTML = `
    <td class="col-select">
      <input type="checkbox" data-action="select-file" ${selectable ? "" : "disabled"} ${checked ? "checked" : ""} />
    </td>
    <td>
      <span class="file-line">
        <span class="file-order" title="Trascina per riordinare">${index + 1}.</span>
        <span class="file-name" title="${escapeHtml(file.original_name)}">${escapeHtml(file.original_name)}</span>
      </span>
      ${file.error ? `<span class="file-detail" style="color:var(--error)">${escapeHtml(file.error)}</span>` : ""}
    </td>
    <td><span class="badge badge-${file.status}">${FILE_STATUS_LABEL[file.status] ?? file.status}</span></td>
    <td class="col-progress">
      <div class="progress"><div class="progress-bar" style="width:${(progress.percent ?? 0).toFixed(1)}%"></div></div>
      <span class="file-detail" data-field="file-progress">${fileProgressText(file, passLabel)}</span>
    </td>
    <td>
      <span class="file-detail">in ${formatSize(file.input_size_bytes)}</span>
      <span class="file-detail">out ${formatSize(file.output_size_bytes)}</span>
       ${file.vmaf ? `<span class="file-detail">${vmafText(file.vmaf)}</span>` : ""}
       ${file.vmaf_analysis ? `<span class="file-detail" title="${escapeHtml(analisiTooltip(file.vmaf_analysis))}">${analisiText(file.vmaf_analysis)}</span>` : ""}
    </td>
    <td class="col-actions">
      <div class="row-actions">
        <button class="button" data-action="move-up" title="Sposta su" aria-label="Sposta su" ${canReorder && index > 0 ? "" : "disabled"}>↑</button>
        <button class="button" data-action="move-down" title="Sposta giù" aria-label="Sposta giù" ${canReorder && index < job.files.length - 1 ? "" : "disabled"}>↓</button>
        <button class="button" data-action="start-file" title="Avvia solo questo file" ${file.status === "pending" && job.status !== "running" ? "" : "disabled"}>Avvia</button>
        <button class="button" data-action="show-log">Log</button>
        <button class="button danger" data-action="stop-file" title="Ferma questo file" ${file.status === "running" ? "" : "disabled"}>Ferma</button>
        <button class="button" data-action="download-file" ${selectable ? "" : "disabled"}>Scarica</button>
        <button class="button danger" data-action="remove-file" ${file.status === "running" ? "disabled" : ""}>Rimuovi</button>
      </div>
    </td>`;
  return row;
}

/** Un file si scarica se ha prodotto un output, anche parziale. */
function isDownloadable(file) {
  const withOutput = file.status === "completed" || file.status === "skipped" || file.status === "cancelled";
  return withOutput && file.output_size_bytes !== null && file.output_size_bytes !== undefined;
}
function fileProgressText(file, passLabel) {
  const progress = file.progress ?? {};
  if (file.status === "running") {
    return `${(progress.percent ?? 0).toFixed(1)}% · ${formatClock(progress.elapsed_seconds)} / ${formatClock(
      progress.total_seconds,
    )} · ${progress.speed ?? "N/D"} · ETA ${formatClock(progress.eta_seconds)}${passLabel}`;
  }
  if (file.status === "completed" || file.status === "skipped") {
    return `terminato ${formatDateTime(file.finished_at)}`;
  }
  return FILE_STATUS_LABEL[file.status] ?? file.status;
}

/** Punteggio VMAF del file, o il motivo per cui manca. */
function vmafText(vmaf) {
  if (vmaf.error) return `VMAF non disponibile: ${escapeHtml(vmaf.error)}`;
  if (typeof vmaf.score !== "number") return "VMAF non disponibile";
  return `VMAF ${vmaf.score.toFixed(2)} (${escapeHtml(vmaf.model)})`;
}

/** Esito dell'analisi: CRF scelto e motivo della scelta. */
function analisiText(analisi) {
  const nota = {
    sopra_soglia: "",
    tutti_sopra_soglia: " (tutti gli step sopra il target)",
    nessuno_sopra_soglia: " (nessuno step sopra il target: usato il CRF impostato)",
    analisi_non_eseguibile: " (analisi non eseguibile)",
  }[analisi.motivo] ?? "";
  return `analisi VMAF: CRF ${escapeHtml(analisi.crf_scelto)}, target ${escapeHtml(analisi.target)}${nota}`;
}

/** Dettaglio per CRF mostrato nel tooltip della riga del file. */
function analisiTooltip(analisi) {
  const risultati = Array.isArray(analisi.risultati) ? analisi.risultati : [];
  const righe = risultati.map((risultato) => {
    const vmaf = typeof risultato.vmaf_medio === "number" ? risultato.vmaf_medio.toFixed(2) : "N/D";
    return `CRF ${risultato.crf}: VMAF ${vmaf}`;
  });
  return righe.length ? righe.join("\n") : "nessun risultato VMAF";
}

function escapeHtml(value) {
  return String(value ?? "").replace(/[&<>"']/g, (character) => {
    return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[character];
  });
}

// -- aggiornamenti mirati --------------------------------------------------

/** Aggiorna solo le barre di progresso: evita di ricostruire il DOM ogni 5s. */
function patchProgress(event) {
  const job = store.jobs.get(event.job_id);
  if (job) {
    job.overall_progress = event.overall_progress;
    const file = job.files.find((item) => item.id === event.file_id);
    if (file) file.progress = event.progress;
  }

  const jobNode = document.querySelector(`.job[data-job-id="${event.job_id}"]`);
  if (!jobNode) return;
  jobNode.querySelector('[data-field="overall-bar"]').style.width = `${event.overall_progress}%`;
  jobNode.querySelector('[data-field="overall-value"]').textContent =
    `${event.overall_progress.toFixed(1)}%`;

  const row = jobNode.querySelector(`tr[data-file-id="${event.file_id}"]`);
  if (!row) return;
  row.querySelector(".col-progress .progress-bar").style.width = `${event.progress.percent}%`;
  const passLabel =
    event.progress.total_passes > 1
      ? ` · passaggio ${event.progress.pass}/${event.progress.total_passes}`
      : "";
  row.querySelector('[data-field="file-progress"]').textContent = fileProgressText(
    { status: "running", progress: event.progress },
    passLabel,
  );
}

// -- log -------------------------------------------------------------------

async function openLog(jobId, fileId, fileName) {
  store.logTarget = { jobId, fileId };
  element("log-title").textContent = `Log di conversione — ${fileName}`;
  const content = element("log-content");
  content.textContent = "caricamento…";
  element("log-overlay").classList.remove("hidden");
  try {
    const body = await api(`/api/jobs/${jobId}/files/${fileId}/log`);
    content.textContent = body.lines.length ? body.lines.join("\n") : "nessuna riga di log";
    content.scrollTop = content.scrollHeight;
  } catch (error) {
    content.textContent = `impossibile leggere il log: ${error.message}`;
  }
}

function closeLog() {
  store.logTarget = null;
  element("log-overlay").classList.add("hidden");
}

function appendLogLine(event) {
  const target = store.logTarget;
  if (!target || target.jobId !== event.job_id || target.fileId !== event.file_id) return;
  const content = element("log-content");
  const atBottom = content.scrollHeight - content.scrollTop - content.clientHeight < 40;
  if (content.textContent === "nessuna riga di log" || content.textContent === "caricamento…") {
    content.textContent = event.line;
  } else {
    content.textContent += `\n${event.line}`;
  }
  if (atBottom) content.scrollTop = content.scrollHeight;
}

// -- azioni ----------------------------------------------------------------

function setUploadStatus(jobId, text) {
  if (text) store.uploads.set(jobId, text);
  else store.uploads.delete(jobId);
  const node = document.querySelector(`.job[data-job-id="${jobId}"] [data-field="upload-status"]`);
  if (node) node.textContent = text;
}

/** `fetch` non espone l'avanzamento dell'invio: serve XMLHttpRequest. */
function sendFile(jobId, file, name, onProgress) {
  return new Promise((resolve, reject) => {
    const form = new FormData();
    form.append("files", file, name);
    const request = new XMLHttpRequest();
    request.open("POST", `/api/jobs/${jobId}/files`);
    request.responseType = "json";
    request.upload.addEventListener("progress", (event) => {
      if (event.lengthComputable) onProgress((event.loaded / event.total) * 100);
    });
    request.addEventListener("load", () => {
      if (request.status >= 200 && request.status < 300) resolve(request.response);
      else reject(new Error(request.response?.error ?? `errore HTTP ${request.status}`));
    });
    request.addEventListener("error", () => reject(new Error("connessione interrotta")));
    request.send(form);
  });
}

/**
 * Un file per richiesta: il limite di dimensione del server vale per richiesta,
 * quindi una cartella intera in una sola lo supererebbe. L'ordine alfabetico è
 * lo stesso che il server applica ai file di una singola richiesta.
 */
async function uploadFiles(jobId, files) {
  if (!files.length) return;
  if (store.uploads.has(jobId)) {
    toast("Un caricamento per questo job è già in corso.", "error");
    return;
  }
  const queue = files
    .map((file) => ({ file, name: file.webkitRelativePath || file.name }))
    .map((item) => ({ ...item, key: item.name.toLowerCase() }))
    .sort((left, right) => (left.key < right.key ? -1 : left.key > right.key ? 1 : 0));
  const maxBytes = (store.defaults?.max_upload_mb ?? Infinity) * 1024 * 1024;
  let uploaded = 0;

  try {
    for (const [index, { file, name }] of queue.entries()) {
      if (file.size > maxBytes) {
        toast(`${name}: supera il limite di ${store.defaults.max_upload_mb} MB`, "error");
        continue;
      }
      const label = `caricamento ${index + 1}/${queue.length}: ${name}`;
      setUploadStatus(jobId, label);
      try {
        const result = await sendFile(jobId, file, name, (percent) =>
          setUploadStatus(jobId, `${label} — ${percent.toFixed(0)}%`),
        );
        uploaded += result.uploaded;
        upsertJob(result.job);
        for (const item of result.rejected ?? []) toast(`${item.name}: ${item.reason}`, "error");
      } catch (error) {
        toast(`Upload di ${name} non riuscito: ${error.message}`, "error");
        // Job eliminato nel frattempo: inutile provare con gli altri.
        if (!store.jobs.has(jobId)) break;
      }
    }
  } finally {
    setUploadStatus(jobId, "");
  }
  if (uploaded) toast(`${uploaded} file caricati.`, "success");
}

/** Il browser scrive su disco man mano, senza tenere il file in memoria né lasciare la pagina. */
function startDownload(url) {
  const link = document.createElement("a");
  link.href = url;
  link.download = "";
  link.click();
}

function downloadSelection(jobId) {
  const ids = [...selectionFor(jobId)];
  if (ids.length) startDownload(`/api/jobs/${jobId}/download?files=${ids.join(",")}`);
}

/** Dimentica tutto lo stato locale di un job eliminato. */
function forgetJob(jobId) {
  store.jobs.delete(jobId);
  store.selection.delete(jobId);
  store.editors.delete(jobId);
  store.expanded.delete(jobId);
}

function upsertJob(view) {
  store.jobs.set(view.id, view);
  render();
}

async function handleJobAction(action, jobId, node, event) {
  const job = store.jobs.get(jobId);
  if (!job) return;

  switch (action) {
    case "toggle-files":
      if (store.expanded.has(jobId)) store.expanded.delete(jobId);
      else store.expanded.add(jobId);
      render();
      break;

    case "edit":
      if (store.editors.has(jobId)) store.editors.delete(jobId);
      else {
        store.editors.set(jobId, buildParamsEditor(job));
        store.expanded.add(jobId);
      }
      render();
      break;

    case "cancel-params":
      store.editors.delete(jobId);
      render();
      break;

    case "save-params": {
      const editor = node.querySelector('[data-field="params-editor"]');
      const concurrency = Number(editor.querySelector('[name="concurrency"]').value);
      try {
        // Ogni sezione modifica solo i propri campi: gli altri restano quelli del job.
        const params =
          codecOf(job) === "h264"
            ? { ...job.params, h264: readH264(editor) }
            : { ...readParams(editor), codec: "av1", h264: job.params.h264 };
        const updated = await api(`/api/jobs/${jobId}`, {
          method: "PATCH",
          body: JSON.stringify({ params, concurrency }),
        });
        store.editors.delete(jobId);
        upsertJob(updated);
        toast("Parametri aggiornati.", "success");
      } catch (error) {
        toast(`Salvataggio non riuscito: ${error.message}`, "error");
      }
      break;
    }

    case "start":
      try {
        // Lo stato arriva via SSE: la risposta può essere più vecchia degli eventi del worker.
        await api(`/api/jobs/${jobId}/start`, { method: "POST" });
      } catch (error) {
        toast(`Avvio non riuscito: ${error.message}`, "error");
      }
      break;

    case "stop":
      try {
        upsertJob(await api(`/api/jobs/${jobId}/stop`, { method: "POST" }));
        toast("Job interrotto.");
      } catch (error) {
        toast(`Stop non riuscito: ${error.message}`, "error");
      }
      break;

    case "delete":
      if (!confirm(`Eliminare il job "${job.name}" e tutti i suoi file dal server?`)) return;
      try {
        await api(`/api/jobs/${jobId}`, { method: "DELETE" });
        forgetJob(jobId);
        render();
        toast("Job eliminato.", "success");
      } catch (error) {
        toast(`Eliminazione non riuscita: ${error.message}`, "error");
      }
      break;

    case "download-all":
      startDownload(`/api/jobs/${jobId}/download`);
      break;

    case "download-selection":
      downloadSelection(jobId);
      break;

    case "select-all": {
      const selection = selectionFor(jobId);
      const selectable = job.files.filter(isDownloadable);
      if (event.target.checked) selectable.forEach((file) => selection.add(file.id));
      else selection.clear();
      render();
      break;
    }

    default:
      break;
  }
}

/** Sposta un file alla posizione indicata; il backend rifiuta il riordino a job in esecuzione. */
async function reorderFile(jobId, fileId, position) {
  try {
    upsertJob(
      await api(`/api/jobs/${jobId}/files/${fileId}/order`, {
        method: "PATCH",
        body: JSON.stringify({ position }),
      }),
    );
  } catch (error) {
    toast(`Riordino non riuscito: ${error.message}`, "error");
  }
}

/** Indica dove cade la riga: sopra se si sale, sotto se si scende. */
function markDropTarget(row, dragged) {
  clearDropMarks();
  if (row === dragged) return;
  const movingDown = dragged.compareDocumentPosition(row) & Node.DOCUMENT_POSITION_FOLLOWING;
  row.classList.add(movingDown ? "drop-after" : "drop-before");
}

function clearDropMarks() {
  for (const node of document.querySelectorAll("tr.drop-before, tr.drop-after")) {
    node.classList.remove("drop-before", "drop-after");
  }
}

async function handleFileAction(action, jobId, fileId, event) {
  const job = store.jobs.get(jobId);
  const file = job?.files.find((item) => item.id === fileId);
  if (!file) return;

  switch (action) {
    case "show-log":
      openLog(jobId, fileId, file.original_name);
      break;

    case "download-file":
      startDownload(`/api/jobs/${jobId}/files/${fileId}/download`);
      break;
    case "start-file":
      try {
        await api(`/api/jobs/${jobId}/files/${fileId}/start`, { method: "POST" });
        toast("Conversione del file avviata.");
      } catch (error) {
        toast(`Avvio del file non riuscito: ${error.message}`, "error");
      }
      break;

    case "stop-file":
      try {
        upsertJob(await api(`/api/jobs/${jobId}/files/${fileId}/stop`, { method: "POST" }));
        toast("File interrotto.");
      } catch (error) {
        toast(`Stop del file non riuscito: ${error.message}`, "error");
      }
      break;

    case "move-up":
    case "move-down": {
      const index = job.files.findIndex((item) => item.id === fileId);
      const position = action === "move-up" ? index - 1 : index + 1;
      if (index < 0 || position < 0 || position >= job.files.length) return;
      await reorderFile(jobId, fileId, position);
      break;
    }

    case "remove-file":
      if (!confirm(`Rimuovere "${file.original_name}" dal job?`)) return;
      try {
        upsertJob(await api(`/api/jobs/${jobId}/files/${fileId}`, { method: "DELETE" }));
      } catch (error) {
        toast(`Rimozione non riuscita: ${error.message}`, "error");
      }
      break;

    case "select-file": {
      const selection = selectionFor(jobId);
      if (event.target.checked) selection.add(fileId);
      else selection.delete(fileId);
      render();
      break;
    }

    default:
      break;
  }
}

// -- eventi SSE ------------------------------------------------------------

/** Riallinea l'elenco dei job: gli eventi persi mentre si era scollegati non tornano. */
async function reloadJobs() {
  try {
    const jobs = await api("/api/jobs");
    const present = new Set(jobs.map((job) => job.id));
    for (const jobId of [...store.jobs.keys()]) {
      if (!present.has(jobId)) forgetJob(jobId);
    }
    jobs.forEach((job) => store.jobs.set(job.id, job));
  } catch (error) {
    toast(`Impossibile leggere i job: ${error.message}`, "error");
  }
  render();
}

function connectEvents() {
  const indicator = element("connection");
  const source = new EventSource("/api/events");

  source.addEventListener("open", () => {
    indicator.textContent = "in ascolto";
    indicator.className = "badge badge-completed";
    reloadJobs();
  });

  source.addEventListener("error", () => {
    indicator.textContent = "riconnessione…";
    indicator.className = "badge badge-stopped";
  });

  source.addEventListener("message", (message) => {
    let event;
    try {
      event = JSON.parse(message.data);
    } catch (_) {
      return;
    }
    switch (event.type) {
      case "job_updated":
        store.jobs.set(event.job.id, event.job);
        render();
        break;
      case "job_deleted":
        forgetJob(event.job_id);
        render();
        break;
      case "file_progress":
        patchProgress(event);
        break;
      case "file_log":
        appendLogLine(event);
        break;
      default:
        break;
    }
  });
}

// -- avvio -----------------------------------------------------------------

function bindNewJobForm() {
  const panel = element("new-job-panel");
  const form = element("new-job-form");

  element("new-job-button").addEventListener("click", () => {
    panel.classList.toggle("hidden");
    if (!panel.classList.contains("hidden")) element("job-name").focus();
  });
  element("new-job-cancel").addEventListener("click", () => panel.classList.add("hidden"));
  element("param-mode").addEventListener("change", () => applyModeVisibility(form));

  form.addEventListener("submit", async (submit) => {
    submit.preventDefault();
    const concurrency = Number(element("job-concurrency").value) || store.defaults.concurrency;
    const params =
      store.section === "h264"
        ? { ...paramsFromDefaults(), codec: "h264", h264: readH264(form) }
        : { ...readParams(form), codec: "av1", h264: paramsFromDefaults().h264 };
    try {
      const created = await api("/api/jobs", {
        method: "POST",
        body: JSON.stringify({
          name: element("job-name").value,
          params,
          concurrency,
        }),
      });
      upsertJob(created);
      store.expanded.add(created.id);
      panel.classList.add("hidden");
      form.reset();
      resetNewJobForm();
      render();
      toast("Job creato. Aggiungi i file da convertire.", "success");
    } catch (error) {
      toast(`Creazione non riuscita: ${error.message}`, "error");
    }
  });
}

function resetNewJobForm() {
  const form = element("new-job-form");
  writeParams(form, paramsFromDefaults());
  writeH264(form, paramsFromDefaults().h264);
  element("job-concurrency").value = store.defaults.concurrency;
}

/** Attiva una sezione: schede, campi del form di creazione ed elenco dei job. */
function applySection(section) {
  store.section = section;
  localStorage.setItem("section", section);
  document.querySelectorAll(".section-tab").forEach((tab) => {
    const active = tab.dataset.section === section;
    tab.classList.toggle("active", active);
    tab.setAttribute("aria-pressed", String(active));
  });
  const form = element("new-job-form");
  form
    .querySelectorAll("[data-codec]")
    .forEach((node) => node.classList.toggle("hidden", node.dataset.codec !== section));
  disableHiddenFields(form);
  element("new-job-title").textContent = `Nuovo job di conversione ${SECTION_LABEL[section]}`;
  render();
}

function bindSections() {
  document.querySelectorAll(".section-tab").forEach((tab) => {
    tab.addEventListener("click", () => applySection(tab.dataset.section));
  });
}

function bindDelegatedEvents() {
  const jobs = element("jobs");

  jobs.addEventListener("click", (event) => {
    const button = event.target.closest("[data-action]");
    if (!button || button.tagName === "INPUT") return;
    const jobNode = button.closest(".job");
    if (!jobNode) return;
    const row = button.closest("tr[data-file-id]");
    if (row) handleFileAction(button.dataset.action, jobNode.dataset.jobId, row.dataset.fileId, event);
    else handleJobAction(button.dataset.action, jobNode.dataset.jobId, jobNode, event);
  });

  jobs.addEventListener("dragstart", (event) => {
    const row = event.target.closest("tr[data-file-id]");
    if (!row || !row.draggable) {
      event.preventDefault();
      return;
    }
    store.drag = { jobId: row.closest(".job").dataset.jobId, fileId: row.dataset.fileId };
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", row.dataset.fileId);
    row.classList.add("dragging");
  });
  jobs.addEventListener("dragover", (event) => {
    const row = event.target.closest("tr[data-file-id]");
    if (!store.drag || !row || row.closest(".job").dataset.jobId !== store.drag.jobId) return;
    const dragged = jobs.querySelector(`tr[data-file-id="${store.drag.fileId}"]`);
    if (!dragged) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    markDropTarget(row, dragged);
  });
  jobs.addEventListener("drop", (event) => {
    const drag = store.drag;
    const row = event.target.closest("tr[data-file-id]");
    store.drag = null;
    clearDropMarks();
    if (!drag || !row || row.closest(".job").dataset.jobId !== drag.jobId) return;
    event.preventDefault();
    const job = store.jobs.get(drag.jobId);
    const position = job?.files.findIndex((file) => file.id === row.dataset.fileId) ?? -1;
    if (position < 0 || row.dataset.fileId === drag.fileId) return;
    reorderFile(drag.jobId, drag.fileId, position);
  });
  jobs.addEventListener("dragend", (event) => {
    store.drag = null;
    clearDropMarks();
    event.target.classList?.remove("dragging");
    if (store.renderPending) {
      store.renderPending = false;
      render();
    }
  });
  jobs.addEventListener("change", (event) => {
    const input = event.target.closest("[data-action]");
    if (!input) return;
    const jobNode = input.closest(".job");
    if (!jobNode) return;
    const jobId = jobNode.dataset.jobId;
    const action = input.dataset.action;

    if (action === "upload-files" || action === "upload-folder") {
      uploadFiles(jobId, [...input.files]);
      input.value = "";
      return;
    }
    const row = input.closest("tr[data-file-id]");
    if (row) handleFileAction(action, jobId, row.dataset.fileId, event);
    else handleJobAction(action, jobId, jobNode, event);
  });
}

async function main() {
  element("log-close").addEventListener("click", closeLog);
  element("log-overlay").addEventListener("click", (event) => {
    if (event.target === element("log-overlay")) closeLog();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeLog();
  });

  fillH264Grid(element("h264-grid"));
  try {
    store.defaults = await api("/api/defaults");
    resetNewJobForm();
  } catch (error) {
    toast(`Impossibile leggere la configurazione: ${error.message}`, "error");
    store.defaults = { params: {}, concurrency: 1 };
  }

  bindNewJobForm();
  bindDelegatedEvents();
  bindSections();
  applySection(store.section);

  // Chiudere la pagina interromperebbe il trasferimento in corso.
  window.addEventListener("beforeunload", (event) => {
    if (store.uploads.size) event.preventDefault();
  });
  await reloadJobs();
  connectEvents();
}

main();
