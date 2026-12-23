// Page de Meeting Companion (la caméra est dans camera.js). Reçoit les événements de
// la séance par l'IPC de Tauri et envoie les commandes (démarrer, question, note…). Aucune
// donnée ne quitte la machine depuis cette page : elle ne parle qu'au programme.
"use strict";

const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};
const icon = (name, cls = "") => {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("class", `ic ${cls}`.trim());
  s.setAttribute("aria-hidden", "true");
  const u = document.createElementNS("http://www.w3.org/2000/svg", "use");
  u.setAttribute("href", `#i-${name}`);
  s.append(u);
  return s;
};
const setCurrent = (node, on) => (on ? node.setAttribute("aria-current", "page") : node.removeAttribute("aria-current"));

// Question dans une fenêtre de l'appli (les boîtes du navigateur afficheraient l'adresse de
// la page). Avec value, demande aussi un texte, passé à onYes. opts.title : titre en gras (sinon
// le texte lui-même) ; opts.danger : bouton rouge (ce qui arrête ou efface quelque chose).
let askYes = null;
function ask(text, onYes, yes = "Confirmer", value = null, opts = {}) {
  if ($("askbox").open) { $("askbox").returnValue = ""; $("askbox").close(); }   // la nouvelle question remplace
  $("askbox-title").textContent = opts.title || text;
  $("askbox-text").textContent = opts.title ? text : "";
  $("askbox-text").hidden = !opts.title;
  $("askbox-yes").textContent = yes;
  $("askbox-yes").className = opts.danger ? "btn danger" : "btn primary";
  $("askbox-input").hidden = value === null;
  $("askbox-input").value = value ?? "";
  askYes = onYes;
  $("askbox").returnValue = "";
  $("askbox").showModal();
  if (value !== null) $("askbox-input").select();
  else $(opts.danger ? "askbox-no" : "askbox-yes").focus();
}
$("askbox-no").onclick = () => $("askbox").close();
$("askbox").onclose = () => { if ($("askbox").returnValue === "yes") askYes($("askbox-input").value); };

// La fenêtre se ferme pendant un travail : le programme demande d'abord ici.
function confirmQuit(what) {
  ask(`En cours : ${what}. Tout sera arrêté ; ce qui est déjà transcrit ou enregistré est conservé.`,
      () => window.__TAURI__?.core.invoke("quit_app"), "Arrêter et quitter", null,
      { title: "Quitter Meeting Companion ?", danger: true });
}

let link = null;              // envoi d'une commande au programme (connect)
let state = "idle";
let elapsedBase = 0;          // secondes enregistrées au dernier événement d'état
let elapsedAt = 0;            // performance.now() de ce dernier événement
let defaults = {};
let view = "meeting";         // meeting (nouvelle ou en cours) | history | camera | settings
let liveDismissed = true;     // après l'arrêt : retour à « Nouvelle réunion » demandé
let liveName = null;          // dossier de la séance en cours ou qui vient de finir
let currentMeeting = null;
let meetingData = null;
let meetingsList = [];
let activeTab = "synthese";
let pendingLine = 0;          // ligne de transcription à montrer (résultat de recherche)
let llmOptions = [];
let callApp = null;           // appli de visio détectée (Teams, Zoom…)
let soundResult = null;       // dernier test du son
const aiNodes = new Map();    // id → {a, body, live, text, done} ou {rolling}
let recapNode = null;
let recapAfter = true;       // la séance en cours finit par une synthèse (choix du départ)
// Synthèse relancée depuis une réunion passée : elle s'écrit dans l'onglet Synthèse de la
// réunion ouverte (squelette, puis texte au fil de l'eau).
let historyRecap = null;      // {name, model, text, frame}
let replaying = false;        // rejeu de la séance au rechargement : pas de notifications

const ACTIVE = ["starting", "recording", "paused", "stopping"];
const APP_NAMES = { teams: "Teams", zoom: "Zoom", meet: "Google Meet", webex: "Webex", discord: "Discord",
                    slack: "Slack", skype: "Skype", chrome: "Chrome", chromium: "Chromium",
                    "msedge.exe": "Edge", firefox: "Firefox", brave: "Brave", vivaldi: "Vivaldi" };
const STT_HINTS = { parakeet: "Rapide et juste (conseillé)", tiny: "Très rapide, moins juste", base: "Rapide", small: "Rapide (~1 s de délai)",
                    medium: "Équilibré", "large-v3-turbo": "Le plus juste (~2 s de délai)" };
const LANGS = { fr: "Français", en: "Anglais", auto: "Langue automatique" };
const pad2 = (n) => String(n).padStart(2, "0");

// --- réglages mémorisés dans la page --------------------------------------------------

// stt_v : version des réglages de transcription. 2 = Parakeet par défaut : le modèle
// mémorisé avant (« small » partout) masquerait le nouveau défaut, on l'oublie une seule
// fois. saveSettings pose toujours le marqueur, donc les choix faits ensuite sont respectés.
const STT_V = 2;
function migrateSettings(s) {
  if (s.stt_v === STT_V) return s;
  const { stt_model, ...rest } = s;
  saveSettings(rest);
  return { ...rest, stt_v: STT_V };
}
// Seul point de lecture des réglages : la migration s'applique à chaque lecture.
function loadSettings() {
  let s;
  try { s = JSON.parse(localStorage.getItem("settings") || "{}"); } catch (e) { s = {}; }
  if (!s || typeof s !== "object" || Array.isArray(s)) s = {};
  return migrateSettings(s);
}
// Seul point d'écriture des réglages : le marqueur y est toujours posé.
function saveSettings(s) {
  try { localStorage.setItem("settings", JSON.stringify({ ...s, stt_v: STT_V })); } catch (e) { /* stockage refusé */ }
}
// Les champs de la séance sont répartis dans la page (Nouvelle réunion, Réglages) et
// rattachés au formulaire caché par form="settings-form" : form.elements les réunit tous.
function readForm() {
  const o = {};
  for (const input of $("settings-form").elements) {
    if (!input.name) continue;
    o[input.name] = input.type === "checkbox" ? input.checked : input.value;
  }
  return o;
}
function fillForm(o) {
  for (const input of $("settings-form").elements) {
    if (!input.name || !(input.name in o)) continue;
    if (input.type === "checkbox") input.checked = !!o[input.name];
    else input.value = o[input.name] ?? "";
  }
}
function remember() { saveSettings({ ...readForm(), llm: $("llm").value }); }
document.addEventListener("change", (ev) => {
  if (ev.target.form?.id === "settings-form") { remember(); updateChecks(); }
});

// --- connexion ------------------------------------------------------------------------

// Le programme : commandes ({cmd: …}) et événements ({type: …}) par l'IPC de Tauri, sans
// serveur local ni jeton. Les événements arrivent par un canal ouvert une fois ; les
// commandes partent une par une et sont traitées dans l'ordre (rust/app/src/hub.rs).
async function connect() {
  const { Channel, invoke } = window.__TAURI__.core;
  const channel = new Channel();
  channel.onmessage = (e) => handle(e);
  link = (msg) => invoke("send", { msg }).catch((err) => toast(`Commande impossible : ${err}`, "error"));
  await invoke("connect", { channel });
  for (const cmd of ["options", "profiles", "keys", "share_settings", "meetings"]) send({ cmd });
}
function send(msg) {
  if (link) link(msg);
  else toast("Meeting Companion ne répond pas : relance-le (icône du menu ou `meeting-companion`).", "error");
}

// --- événements -----------------------------------------------------------------------

function handle(e) {
  switch (e.type) {
    case "hello": return onHello(e);
    case "options": return onOptions(e);
    case "gpus": return onGpus(e);
    case "sound_test": return onSoundTest(e);
    case "diagnostic": return download(`meeting-companion-diagnostic-${new Date().toISOString().slice(0, 10)}.txt`, e.text);
    case "meetings": return onMeetings(e.items);
    case "profiles": return onProfiles(e.items, e.selected);
    case "keys": return onKeys(e.items);
    case "actions": return onActions(e);
    case "share_settings": return onShareSettings(e);
    case "call_detected": return onCall(e);
    case "voice": return onVoice(e);
    case "search": return onSearch(e);
    case "history_start": return historyStart(e);
    case "history_chunk": return historyChunk(e.text);
    case "history_end": return historyEnd(e);
    case "meeting": return onMeeting(e);
    case "meeting_deleted": return onMeetingDeleted(e);
    case "state": return onState(e);
    case "log": return onLog(e);
    case "confirm_quit": return confirmQuit(e.what);
    case "line": return addLine(e);
    case "partial": return setPartial(e.who, e.text);
    case "partial_end": return setPartial(e.who, null);
    case "retranscribe_start": return retranscribeStart(e);
    case "retranscribe_progress": return retranscribeProgress(e);
    case "retranscribe_end": return retranscribeEnd(e);
    case "ai_start": return aiStart(e);
    case "ai_chunk": return aiChunk(e.id, e.text);
    case "ai_end": return aiEnd(e);
    case "recap_start": return recapStart(e);
    case "recap_chunk": return recapChunk(e);
    case "recap_end": return recapEnd(e);
    default:
      if (e.type.startsWith("cam_")) return camHandle(e);
      if (e.type === "documents" || e.type.startsWith("doc_")) return docHandle(e);
  }
}

function onHello(e) {
  defaults = e.defaults;
  recapAfter = e.recap_after ?? true;
  $("meetings-dir").textContent = defaults.meetings_dir;
  $("version").textContent = defaults.version || "";
  fillForm({ ...defaults, recap: true, hq: true, rolling: true, stt_device: "auto", ...loadSettings(), title: "" });
  send({ cmd: "stt_device", value: $("stt-device").value });   // aussi pour la retranscription
  clearLive();
  $("auto").checked = $("auto-setting").checked = !!e.auto;
  liveName = e.dir ? e.dir.split(/[\\/]/).pop() : null;
  if (liveName) setLiveTitle(meetingTitle({ name: liveName }));
  replaying = true;
  try { for (const ev of e.backlog) handle(ev); } finally { replaying = false; }
  for (const [id, text] of Object.entries(e.ai_text || {})) {
    const n = aiNodes.get(Number(id));
    if (n && !n.done) aiChunk(Number(id), text);
  }
  // Une séance en cours, ou terminée avec du contenu : on la montre.
  liveDismissed = !(ACTIVE.includes(e.state) || (e.state === "stopped" && e.backlog.length));
  onState({ state: e.state, elapsed: e.elapsed, dir: e.dir });
  if (e.camera) camHello(e.camera);
  updateChecks();
}

function clearLive() {
  $("transcript").replaceChildren(emptyNote("transcript"));
  $("chat").replaceChildren(emptyNote("chat"));
  $("rolling").hidden = true;
  $("rolling-body").replaceChildren();
  $("latency").textContent = "";
  aiNodes.clear();
  if (recapNode) cancelAnimationFrame(recapNode.frame);
  recapNode = null;
  for (const k of Object.keys(partials)) delete partials[k];
}

function emptyNote(which) {
  return which === "transcript"
    ? el("p", "empty", "La transcription s'affiche ici dès que quelqu'un parle.")
    : el("p", "empty", "Pose une question sur ce qui vient d'être dit : « qu'a-t-on décidé pour jeudi ? », « résume les 5 dernières minutes ».");
}

function setLiveTitle(t) {
  $("live-title").textContent = t;
  $("side-live-title").textContent = t;
}

// --- navigation -------------------------------------------------------------------------

function liveShown() { return ACTIVE.includes(state) || (state === "stopped" && !liveDismissed); }

function renderViews() {
  const v = view;
  const live = liveShown();
  $("start-view").hidden = !(v === "meeting" && !live);
  $("live-view").hidden = !(v === "meeting" && live);
  $("history-view").hidden = v !== "history";
  $("camera-view").hidden = v !== "camera";
  $("documents-view").hidden = v !== "documents";
  $("settings-view").hidden = v !== "settings";
  setCurrent($("nav-new"), v === "meeting" && !live);
  setCurrent($("side-live"), v === "meeting" && live && ACTIVE.includes(state));
  setCurrent($("nav-camera"), v === "camera");
  setCurrent($("nav-documents"), v === "documents");
  setCurrent($("nav-settings"), v === "settings");
  // Réunion passée ouverte, ou séance qui vient de finir (déjà rangée dans la liste).
  const shown = v === "history" ? currentMeeting : v === "meeting" && live && state === "stopped" ? liveName : null;
  for (const b of $("meetings").querySelectorAll(".item")) setCurrent(b, b.dataset.name === shown);
}
function showView(v) {
  view = v;
  renderViews();
  closeMenus();
  closeOverlay();
  if (v === "camera") camOpened();
  if (v === "documents") docOpened();
}
for (const b of document.querySelectorAll("[data-view]")) b.addEventListener("click", () => showView(b.dataset.view));
$("side-live").onclick = () => showView("meeting");

// « Nouvelle réunion » : l'écran de départ ; la séance finie qu'on regardait est rangée.
function newMeeting() {
  if (ACTIVE.includes(state)) {
    toast("Une transcription est en cours : arrête-la avant d'en démarrer une autre.");
    return showView("meeting");
  }
  if (!liveDismissed) {
    liveDismissed = true;
    $("settings-form").elements.title.value = "";
  }
  showView("meeting");
}
$("nav-new").onclick = newMeeting;
$("btn-new").onclick = newMeeting;

// Carte graphique pour Whisper : ce qui sera vraiment utilisé, et pourquoi.
function onGpus(e) {
  const auto = $("stt-device").value === "auto";
  let t;
  if (e.using !== "processeur") t = `Carte utilisée : ${e.using}${auto ? " (processeur sur batterie)" : ""}`;
  else {
    const found = e.gpus.find((g) => !g.integrated);
    t = e.reason;
    if (found && e.battery) t += `. ${found.name} servira sur secteur`;
    else if (found && $("stt-device").value === "cpu") t += `. Carte trouvée : ${found.name}`;
  }
  $("gpu-status").textContent = `${t}.`;
}
$("stt-device").addEventListener("change", () => send({ cmd: "stt_device", value: $("stt-device").value }));

function showSection(name) {
  if (name === "transcription") send({ cmd: "gpus" });       // secteur ou batterie : à jour
  for (const b of $("settings-nav").children) setCurrent(b, b.dataset.section === name);
  for (const s of document.querySelectorAll(".settings-body section[data-section]")) s.hidden = s.dataset.section !== name;
}
for (const b of $("settings-nav").children) b.onclick = () => showSection(b.dataset.section);
for (const b of document.querySelectorAll("[data-goto]")) b.addEventListener("click", () => { showView("settings"); showSection(b.dataset.goto); });

// Barre latérale : masquable (mémorisé) ; dans une fenêtre étroite ou un texte agrandi,
// elle s'ouvre par-dessus le contenu.
const narrow = matchMedia("(max-width: 860px)");
function sidebarShown() {
  const root = document.documentElement;
  return narrow.matches ? root.classList.contains("side-open") : root.dataset.sidebar !== "hidden";
}
function syncSideToggles() {
  for (const b of document.querySelectorAll(".side-toggle")) b.setAttribute("aria-expanded", sidebarShown() ? "true" : "false");
}
function setOverlay(open) {
  document.documentElement.classList.toggle("side-open", open);
  $("scrim").hidden = !open;
  syncSideToggles();
  if (open) $("search-input").focus();
}
function closeOverlay() { if (document.documentElement.classList.contains("side-open")) setOverlay(false); }
function toggleSidebar() {
  if (narrow.matches) return setOverlay(!document.documentElement.classList.contains("side-open"));
  const root = document.documentElement;
  const hide = root.dataset.sidebar !== "hidden";
  if (hide) root.dataset.sidebar = "hidden";
  else delete root.dataset.sidebar;
  try { localStorage.setItem("sidebar", hide ? "hidden" : "shown"); } catch (e) { /* stockage refusé */ }
  syncSideToggles();
}
for (const b of document.querySelectorAll(".side-toggle")) b.onclick = toggleSidebar;
$("scrim").onclick = () => setOverlay(false);
narrow.addEventListener("change", () => setOverlay(false));
syncSideToggles();

// Onglets (rôle tab) : flèches gauche et droite pour passer de l'un à l'autre.
function tabKeys(list) {
  list.addEventListener("keydown", (ev) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(ev.key)) return;
    const tabs = [...list.querySelectorAll('[role="tab"]')];
    const i = tabs.indexOf(document.activeElement);
    if (i < 0) return;
    ev.preventDefault();
    const next = ev.key === "Home" ? 0 : ev.key === "End" ? tabs.length - 1
      : (i + (ev.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
    tabs[next].focus();
    tabs[next].click();
  });
}
function syncTabs(list, selected) {
  for (const t of list.querySelectorAll('[role="tab"]')) {
    const on = t === selected;
    t.setAttribute("aria-selected", on ? "true" : "false");
    t.tabIndex = on ? 0 : -1;
  }
}

// Réunion en cours, fenêtre étroite : transcription ou assistant, l'un après l'autre.
function showLivePane(p) {
  document.querySelector(".live-body").dataset.pane = p;
  syncTabs(document.querySelector(".live-switch"), $(p === "ia" ? "pane-ia" : "pane-tr"));
}
$("pane-tr").onclick = () => showLivePane("tr");
$("pane-ia").onclick = () => showLivePane("ia");
tabKeys(document.querySelector(".live-switch"));
showLivePane("tr");

// --- thème --------------------------------------------------------------------------------

function applyTheme(t) {
  const root = document.documentElement;
  if (t === "light" || t === "dark") root.dataset.theme = t;
  else delete root.dataset.theme;
  try { localStorage.setItem("theme", t); } catch (e) { /* stockage refusé */ }
}
{
  let t = "system";
  try { t = localStorage.getItem("theme") || "system"; } catch (e) { /* stockage refusé */ }
  const radio = document.querySelector(`#theme-pick input[value="${t}"]`);
  if (radio) radio.checked = true;
  for (const r of document.querySelectorAll("#theme-pick input")) r.onchange = () => applyTheme(r.value);
}

// --- accueil au premier lancement ------------------------------------------------------

function welcomed() {
  try { return localStorage.getItem("welcomed") === "1"; } catch (e) { return true; }
}
function openWelcome() {
  const f = $("settings-form").elements;
  $("w-name").value = f.name.value;
  for (const [id, name] of [["w-speaker", "speaker"], ["w-mic", "mic"]]) {
    $(id).replaceChildren(...[...f[name].options].map((o) => o.cloneNode(true)));
    $(id).value = f[name].value;
  }
  const ready = llmOptions.find((o) => !o.id.startsWith("ollama:") && !o.id.startsWith("claude:"));
  $("w-ai-state").textContent = ready ? `Prête (${ready.group.replace(/[()]/g, "")}) : rien à faire.`
    : llmOptions.length ? "Seulement l'IA locale (Ollama), lente. Une clé gratuite est bien plus rapide."
    : "Aucune pour l'instant. Une clé gratuite suffit.";
  $("w-key").hidden = !!ready;
  $("w-test-result").replaceChildren();
  if (!$("welcome").open) $("welcome").showModal();
}
function closeWelcome() {
  try { localStorage.setItem("welcomed", "1"); } catch (e) { /* stockage refusé */ }
  $("welcome").close();
}
$("w-test").onclick = () => {
  $("w-test").disabled = true;
  $("w-test-result").replaceChildren(el("div", "", "Écoute pendant 3 s…"));
  send({ cmd: "sound_test", options: { speaker: $("w-speaker").value, mic: $("w-mic").value } });
};
$("w-later").onclick = closeWelcome;
$("w-done").onclick = () => {
  const f = $("settings-form").elements;
  f.name.value = $("w-name").value.trim();
  f.speaker.value = $("w-speaker").value;
  f.mic.value = $("w-mic").value;
  remember();
  const key = $("w-gemini").value.trim();
  if (key) send({ cmd: "keys_save", values: { GEMINI_API_KEY: key } });
  $("w-gemini").value = "";
  closeWelcome();
  updateChecks();
};
$("welcome-again").onclick = openWelcome;
$("diagnostic").onclick = () => { send({ cmd: "diagnostic" }); toast("Diagnostic en préparation…", "info"); };

// --- test du son et « Avant de démarrer » -------------------------------------------------

$("btn-soundtest").onclick = () => {
  if (ACTIVE.includes(state)) return toast("Test du son impossible pendant un enregistrement.");
  const f = $("settings-form").elements;
  $("btn-soundtest").disabled = true;
  $("btn-soundtest").textContent = "Écoute…";
  $("soundtest-hint").hidden = false;
  send({ cmd: "sound_test", options: { speaker: f.speaker.value, mic: f.mic.value } });
};
function onSoundTest(e) {
  $("w-test").disabled = $("btn-soundtest").disabled = false;
  $("btn-soundtest").textContent = "Tester le son (3 s)";
  $("soundtest-hint").hidden = true;
  soundResult = e;
  updateChecks();
  const box = $("w-test-result");
  box.replaceChildren();
  if (e.error) return box.append(el("div", "err", `Test impossible : ${e.error}`));
  const rows = [["moi", "Ton micro", "parle plus près, ou choisis un autre micro"],
                ["eux", "Son de l'appel", "lance une vidéo pendant le test, ou choisis une autre sortie"]];
  for (const [key, label, hint] of rows) {
    const r = e[key];
    if (!r) continue;
    const text = r.error ? `${label} : erreur (${r.error})`
      : r.heard ? `✓ ${label} : entendu (${r.db} dB)` : `✗ ${label} : rien entendu (${r.db} dB) : ${hint}`;
    box.append(el("div", r.heard ? "ok" : "err", text));
  }
}
const CHECK_ICONS = { ok: "check", err: "xcircle", warn: "warn", todo: "todo" };
function setCheck(id, level, text) {
  const li = $(id);
  const chk = li.querySelector(".chk");
  chk.className = `chk ${level}`;
  chk.replaceChildren(icon(CHECK_ICONS[level]));
  li.querySelector("small").textContent = text;
}
function updateChecks() {
  const f = $("settings-form").elements;
  const heard = (r) => (!r ? " · pas encore vérifié" : r.error ? ` · erreur au test` : r.heard ? ` · entendu (${r.db} dB)` : " · rien entendu au test");
  const lvl = (r) => (!r ? "todo" : r.error || !r.heard ? "err" : "ok");
  if (!f.mic_enabled.checked) setCheck("chk-mic", "warn", "Non transcrit (Réglages, Son)");
  else setCheck("chk-mic", lvl(soundResult?.moi), (f.mic.value || "Automatique : celui de l'appli de visio") + heard(soundResult?.moi));
  setCheck("chk-spk", lvl(soundResult?.eux), (f.speaker.value || (callApp ? `Automatique : ${callApp}` : "Automatique : la sortie de l'appli de visio")) + heard(soundResult?.eux));
  setCheck("chk-stt", "ok", STT_HINTS[f.stt_model.value] ? `${sttName(f.stt_model.value)}, ${STT_HINTS[f.stt_model.value].toLowerCase()}` : f.stt_model.value || "Prête");
  const ai = llmOptions.length > 0;
  setCheck("chk-ai", ai ? "ok" : "warn", ai ? llmLabel($("llm").selectedOptions[0]) : "Aucune clé pour l'instant");
  $("chk-ai-link").textContent = ai ? "Changer" : "Configurer";
  $("ai-banner").hidden = ai;
}
const sttName = (v) => (v === "parakeet" ? "Parakeet" : `Whisper ${v}`);
// « Gemini (Gratuit, tes clés) » : le nom de l'IA et d'où elle vient.
function llmLabel(opt) {
  if (!opt) return "Prête";
  const group = opt.parentElement?.label || "";
  return group ? `${opt.textContent} · ${group.replace(/[()]/g, "").toLowerCase()}` : opt.textContent;
}

// --- menus : IA, modèles, périphériques ----------------------------------------------------

function fillLlm(sel, items) {
  sel.replaceChildren();
  const groups = {};
  for (const o of items) {
    if (!groups[o.group]) { groups[o.group] = el("optgroup"); groups[o.group].label = o.group; sel.append(groups[o.group]); }
    const opt = el("option", null, o.label);
    opt.value = o.id;
    groups[o.group].append(opt);
  }
  if (!items.length) {
    const opt = el("option", null, "Aucune IA disponible");
    opt.value = "none:";
    sel.append(opt);
  }
}
function onOptions(e) {
  llmOptions = e.llm;
  const saved = loadSettings();             // migration stt_v appliquée par loadSettings
  fillLlm($("llm"), e.llm);
  fillLlm($("llm-live"), e.llm);
  const wanted = saved.llm || defaults.llm;
  for (const sel of [$("llm"), $("llm-live")]) if ([...sel.options].some((o) => o.value === wanted)) sel.value = wanted;

  const fill = (name, values) => {
    const s = $("settings-form").elements[name];
    s.replaceChildren(s.options[0], ...values.map((v) => { const o = el("option", null, v); o.value = v; return o; }));
  };
  $("stt").replaceChildren(...e.stt.map((v) => { const o = el("option", null, `${sttName(v)} · ${STT_HINTS[v] || ""}`); o.value = v; return o; }));
  fill("speaker", e.speakers);
  fill("mic", e.mics);
  fillForm({ ...defaults, recap: true, hq: true, rolling: true, ...saved, title: readForm().title || "" });
  if (defaults.confidential) {              // posé dans config.toml : la page ne peut pas le lever
    const box = $("settings-form").elements.confidential;
    box.checked = true;
    box.disabled = true;
    $("confidential-row").title = "Imposé par config.toml (live.confidential = true)";
  }
  updateChecks();
  updateLiveMeta();
  if (!welcomed()) openWelcome();
}
function syncLlm(src) {
  const other = src === $("llm") ? $("llm-live") : $("llm");
  other.value = src.value;
  remember();
  updateChecks();
  updateLiveMeta();
  if (state === "recording" || state === "paused") send({ cmd: "llm", llm: src.value });
}
$("llm").onchange = () => syncLlm($("llm"));
$("llm-live").onchange = () => syncLlm($("llm-live"));

// --- appel détecté ---------------------------------------------------------------------------

function onCall(e) {
  if (ACTIVE.includes(state)) return;
  callApp = APP_NAMES[e.app] || e.app;
  $("call-text").textContent = `Appel détecté dans ${callApp}`;
  $("callbar").hidden = false;
  updateChecks();
}
$("call-start").onclick = () => { $("callbar").hidden = true; startMeeting(); };
$("call-ignore").onclick = () => { $("callbar").hidden = true; };

// --- séance ------------------------------------------------------------------------------------

function startMeeting() {
  const o = readForm();
  o.llm = $("llm").value;
  saveSettings({ ...o, title: "", notes: o.notes });
  recapAfter = o.recap !== false;
  clearLive();
  liveDismissed = false;
  setLiveTitle(o.title.trim() || "Réunion");
  send({ cmd: "start", options: o });
  showLivePane("tr");
  showView("meeting");
}
$("btn-start").onclick = startMeeting;
$("btn-pause").onclick = () => send({ cmd: "pause" });
$("btn-resume").onclick = () => send({ cmd: "resume" });
$("btn-stop").onclick = () => ask("Ce qui est déjà transcrit est conservé.", () => send({ cmd: "stop" }), "Arrêter", null,
                                  { title: "Arrêter la transcription ?", danger: true });

function updateLiveMeta() {
  const f = $("settings-form").elements;
  const opt = $("llm").selectedOptions[0];
  $("live-meta").textContent = [`Écoute ${callApp || "le son de l'appel"} et ton micro`,
    LANGS[f.language.value] || "", opt && llmOptions.length ? `IA : ${opt.textContent}` : "Sans IA"].filter(Boolean).join(" · ");
}

function onState(e) {
  const was = state;
  state = e.state;
  elapsedBase = e.elapsed || 0;
  elapsedAt = performance.now();
  if (e.dir) liveName = e.dir.split(/[\\/]/).pop();
  if (ACTIVE.includes(state)) liveDismissed = false;
  setStatus(state);
  const active = ACTIVE.includes(state);
  const running = state === "recording" || state === "paused";
  $("confidential-badge").hidden = !(e.confidential && running);
  if (active) $("callbar").hidden = true;
  $("btn-pause").hidden = state !== "recording";
  $("btn-resume").hidden = state !== "paused";
  $("btn-stop").hidden = !running;
  $("btn-new").hidden = active;
  $("side-live").hidden = !active;
  $("side-live").classList.toggle("paused", state === "paused");
  $("stt").disabled = active;              // changer de modèle demande de recharger le modèle
  if (state === "stopped" && was !== "stopped") send({ cmd: "meetings" });
  // Synthèse demandée : l'assistant l'annonce dès l'arrêt, sans attendre que l'IA écrive.
  if (state === "stopping" && was !== "stopping" && recapAfter && liveName) recapPending(liveName, "Fin de la transcription…");
  if (state === "stopped" && recapNode?.name === liveName && !recapNode.started) recapPending(liveName, "Préparation de la synthèse…");
  updateLiveMeta();
  renderViews();
  tick();
}

const STATE_LABELS = { idle: "Prêt", starting: "Démarrage…", recording: "Enregistrement", paused: "En pause",
                       stopping: "Arrêt…", stopped: "Terminé", offline: "Déconnecté" };
function setStatus(s) {
  $("status").className = `capsule rec-capsule ${s}`;
  $("status-label").textContent = STATE_LABELS[s] || s;
}

function tick() {
  let t = elapsedBase;
  if (state === "recording") t += (performance.now() - elapsedAt) / 1000;
  const s = Math.floor(t);
  $("timer").textContent = `${pad2(Math.floor(s / 3600))}:${pad2(Math.floor(s / 60) % 60)}:${pad2(s % 60)}`;
  const min = Math.floor(s / 60);
  const label = state === "paused" ? "En pause" : state === "recording" ? "En cours" : STATE_LABELS[state] || "";
  $("side-live-sub").textContent = `${label} · ${min < 60 ? `${min} min` : `${Math.floor(min / 60)} h ${pad2(min % 60)}`}`;
}
setInterval(tick, 1000);

function onLog(e) {
  if (e.level === "info") addRow($("transcript"), "line log", "", "", e.text);
  else if (!replaying) toast(e.text, e.level);
}

function toast(text, level = "warn") {
  const t = el("div", `toast ${level}`);
  t.append(icon(level === "info" ? "check" : level === "error" ? "xcircle" : "warn"), el("span", null, text));
  if (level === "error") t.setAttribute("role", "alert");
  $("toasts").append(t);
  setTimeout(() => t.remove(), level === "error" ? 12000 : 7000);
  t.onclick = () => t.remove();
}

// --- transcription --------------------------------------------------------------------------

function nearBottom(box) { return box.scrollHeight - box.scrollTop - box.clientHeight < 60; }

// Une ligne de transcription : heure, qui parle, texte (en direct et dans une réunion passée).
// Les notes s'affichent à part, en encadré.
function lineEl(stamp, who, text, source) {
  const time = el("time", "t", (stamp || "").slice(0, 5));
  if (stamp) time.title = stamp;
  if (who === "Note") {
    const row = el("div", "note-line");
    const txt = el("span", "txt");
    txt.append(el("b", null, "Note"), document.createTextNode(` · ${text}`));
    row.append(time, txt);
    return row;
  }
  const row = el("div", (source || who) === "Moi" ? "line Moi" : "line");
  const body = el("div");
  body.append(el("span", "who", who), el("span", "txt", text));
  row.append(time, body);
  return row;
}

function appendLive(box, ...nodes) {
  box.querySelector(":scope > .empty")?.remove();
  const stick = nearBottom(box);
  box.append(...nodes);
  // Les phrases en cours restent tout en bas.
  if (box.id === "transcript") for (const p of Object.values(partials)) box.append(p);
  if (stick) box.scrollTop = box.scrollHeight;
  else if (box.id === "transcript") $("jump").hidden = false;
}

function addRow(box, cls, stamp, who, text) {
  const row = cls === "line log" ? el("div", "line log") : lineEl(stamp, who, text);
  if (cls === "line log") {
    const body = el("div");
    body.append(el("span", "txt", text));
    row.append(el("span", "t", ""), body);
  }
  appendLive(box, row);
}

// Aperçu d'une phrase encore en cours (long monologue) : une ligne grisée par
// locuteur, remplacée par la ligne définitive dès qu'elle arrive.
const partials = {};
function setPartial(who, text) {
  const box = $("transcript");
  let row = partials[who];
  if (text === null) { row?.remove(); delete partials[who]; return; }
  if (!row) {
    row = lineEl("…", who, "", who);
    row.classList.add("partial");
    partials[who] = row;
  }
  row.querySelector(".txt").textContent = text;
  appendLive(box);
}

function addLine(e) {
  const source = e.source || e.who;        // « Eux 2 » (voix en direct) vient de « Eux »
  setPartial(source, null);
  appendLive($("transcript"), lineEl(e.stamp, e.who, e.text, source));
  if (e.latency !== undefined) $("latency").textContent = `délai ${e.latency.toFixed(1).replace(".", ",")} s`;
}

$("transcript").addEventListener("scroll", () => { if (nearBottom($("transcript"))) $("jump").hidden = true; });
$("jump").onclick = () => { const b = $("transcript"); b.scrollTop = b.scrollHeight; $("jump").hidden = true; };

// Chaque question à l'IA est épinglée dans la transcription, à l'heure où elle est posée ;
// un clic montre la réponse dans l'assistant.
function addPin(e, target) {
  const row = el("div", "pin");
  row.append(el("time", "t", (e.stamp || "").slice(0, 5)));
  const b = el("button", "chip-q");
  b.append(icon("bubble"), el("span", null, e.kind === "point" ? "Point d'étape demandé" : `Ta question : « ${e.question} »`));
  b.title = "Voir la réponse";
  b.onclick = () => {
    showLivePane("ia");
    target.scrollIntoView({ block: "nearest" });
    target.classList.remove("flash");
    void target.offsetWidth;
    target.classList.add("flash");
  };
  row.append(b);
  appendLive($("transcript"), row);
}

// --- réponses de l'IA -----------------------------------------------------------------------

function chatAppend(...nodes) {
  const box = $("chat");
  box.querySelector(":scope > .empty")?.remove();
  const stick = nearBottom(box);
  box.append(...nodes);
  if (stick) box.scrollTop = box.scrollHeight;
}

function aiStart(e) {
  if (e.kind === "rolling") {               // résumé glissant : encadré à part, pas dans le fil
    $("rolling").hidden = false;
    $("rolling-title").textContent = `Résumé en cours (${(e.stamp || "").slice(0, 5)}…)`;
    aiNodes.set(e.id, { rolling: true, text: "", stamp: e.stamp || "" });
    return;
  }
  const nodes = [];
  let anchor = null;
  if (e.kind === "ask") {
    const q = el("div", "q", e.question);
    q.append(el("small", null, (e.stamp || "").slice(0, 5)));
    nodes.push(q);
    anchor = q;
  }
  const a = el("div", "a" + (e.kind === "suggest" ? " suggest" : ""));
  const title = e.kind === "suggest" ? `Suggestion pour : « ${e.question} »` : (e.kind === "point" ? "Point d'étape" : "");
  if (title) a.append(el("div", "title", title));
  const body = el("div", "md cursor");
  const live = document.createTextNode("");   // complété morceau par morceau (pas de réécriture)
  body.append(live);
  a.append(body);
  nodes.push(a);
  chatAppend(...nodes);
  if (e.kind === "ask" || e.kind === "point") addPin(e, anchor || a);
  aiNodes.set(e.id, { a, body, live, text: "", done: false });
}

function aiChunk(id, text) {
  const n = aiNodes.get(id);
  if (!n) return;
  n.text += text;
  if (n.rolling) return;                    // affiché d'un coup à la fin : pas de clignotement
  n.live.appendData(text);
  const box = $("chat");
  if (nearBottom(box)) box.scrollTop = box.scrollHeight;
}

function aiEnd(e) {
  const n = aiNodes.get(e.id);
  if (!n) return;
  n.done = true;
  if (n.rolling) {
    if (e.error || !(e.text || n.text)) return;           // on garde le résumé précédent
    $("rolling-title").textContent = `Résumé en cours · mis à jour à ${n.stamp.slice(0, 5)}`;
    $("rolling-body").innerHTML = renderMarkdown(e.text || n.text);
    return;
  }
  n.body.classList.remove("cursor");
  n.body.innerHTML = renderMarkdown(e.text || n.text);
  if (e.error) n.a.append(el("div", "err", e.error));
  n.a.append(el("div", "meta", `${e.model} · ${String(e.seconds).replace(".", ",")} s`));
  if (!replaying) $("ai-status").textContent = e.error ? "L'IA n'a pas pu répondre." : "Réponse de l'IA prête.";
}

// Chaque événement de synthèse dit sa réunion (name, et dir) : une synthèse relancée depuis
// une réunion passée (historyRecap) et celle de fin de séance (recapNode, dans l'assistant)
// ne se mélangent jamais. Une synthèse refusée avant de commencer finit par un recap_end
// « refused » : la raison a déjà été dite (message), on retire juste l'attente.
const recapName = (e) => e.name || (e.dir || "").split(/[\\/]/).pop();

function recapStart(e) {
  const name = recapName(e);
  if (historyRecap && historyRecap.name === name) {
    historyRecap.model = e.model;
    if (currentMeeting === name) renderMeeting();
    return;
  }
  const n = recapPending(name, `Synthèse en cours avec ${e.model} · ${Number(e.words).toLocaleString("fr-FR")} mots…`);
  n.started = true;
  if (!replaying) $("ai-status").textContent = "Synthèse en cours.";
}

// Synthèse de fin de séance, dans l'assistant : squelette de l'arrêt jusqu'au premier mot de
// l'IA (dernières phrases à transcrire, chargement du modèle), puis le texte mis en forme au
// fil de l'eau, comme dans une réunion passée.
function recapPending(name, status) {
  let n = recapNode?.name === name ? recapNode : null;
  if (n) {
    n.status = status;
    const st = !n.text && n.slot.querySelector(".recap-status");
    if (st) st.textContent = status;               // le squelette garde son animation
    else renderRecap(n);
    return n;
  }
  const a = el("div", "a");
  a.append(el("div", "title", "Synthèse de la séance"));
  const slot = el("div");
  a.append(slot);
  n = recapNode = { a, slot, name, status, text: "", frame: 0, started: false };
  renderRecap(n);
  chatAppend(a);
  return n;
}

function renderRecap(n) {
  n.frame = 0;
  const box = $("chat");
  const stick = nearBottom(box);
  n.slot.replaceChildren(aiProgress(n.status, n.text));
  if (stick) box.scrollTop = box.scrollHeight;
}

function recapChunk(e) {
  const name = recapName(e);
  if (historyRecap && historyRecap.name === name) {
    historyRecap.text += e.text;
    // Un rendu par image affichée, pas un par morceau reçu.
    if (currentMeeting === name && !historyRecap.frame) {
      historyRecap.frame = requestAnimationFrame(() => { historyRecap && (historyRecap.frame = 0); renderMeeting(); });
    }
    return;
  }
  const n = recapNode?.name === name ? recapNode : null;
  if (!n) return;
  n.text += e.text;
  if (!n.frame) n.frame = requestAnimationFrame(() => renderRecap(n));
}

function recapEnd(e) {
  const name = recapName(e);
  if (historyRecap && historyRecap.name === name) {
    cancelAnimationFrame(historyRecap.frame);
    historyRecap = null;
    if (e.error) toast(`Synthèse impossible : ${e.error}`, "error");
    send({ cmd: "meetings" });
    if (currentMeeting === name) send({ cmd: "meeting", name });   // relit synthese.md
    $("btn-recap").disabled = !currentMeeting;
    syncMoreMenu();
    return;
  }
  const n = recapNode?.name === name ? recapNode : null;
  if (n) {
    cancelAnimationFrame(n.frame);
    recapNode = null;
  }
  if (e.refused) {                           // pas commencée : la raison a été dite à part
    if (n) {
      n.a.remove();
      const box = $("chat");
      if (!box.children.length) box.append(emptyNote("chat"));
    }
    return;
  }
  if (n) {
    n.a.querySelector(".title").textContent = e.error ? "Synthèse impossible"
      : `Synthèse de la séance · ${String(e.seconds).replace(".", ",")} s`;
    // synthese.md commence par un titre et « Générée le … » (lien vers la transcription) :
    // la vue d'une réunion passée les montre à part, l'assistant n'en a pas besoin.
    const text = e.error || !e.markdown ? n.text : synthParts(e.markdown).body;
    const md = el("div", "md");
    md.innerHTML = renderMarkdown(text);
    n.slot.replaceChildren(...(text ? [md] : []));
    if (e.error) n.slot.append(el("div", "err", e.error));
    else {
      const open = el("button", "btn", "Ouvrir la réunion");
      open.onclick = () => openMeeting(name);
      n.slot.append(open);
    }
    if (!replaying) $("ai-status").textContent = e.error ? "Synthèse impossible." : "Synthèse prête.";
  }
  send({ cmd: "meetings" });
  if (currentMeeting === name) send({ cmd: "meeting", name });
  $("btn-recap").disabled = !currentMeeting;
  syncMoreMenu();
}

// --- noms, dates, durées des réunions ---------------------------------------------------------

// « 2026-10-24_14h00_point-projet » → date, et « Point projet » comme titre.
function parseName(name) {
  const m = /^(\d{4})-(\d{2})-(\d{2})_(\d{2})h(\d{2})(?:_(.+))?$/.exec(name || "");
  if (!m) return { date: null, slug: name || "" };
  return { date: new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]), slug: m[6] || "" };
}
function meetingTitle(m) {
  const { slug } = parseName(m.name);
  if (slug && slug !== "live") {
    const t = slug.replace(/[-_]+/g, " ").trim();
    return t.charAt(0).toUpperCase() + t.slice(1);
  }
  return m.subject || "Réunion";
}
function fmtDuration(s) {
  if (!s) return "";
  const min = Math.round(s / 60);
  return min < 60 ? `${Math.max(1, min)} min` : `${Math.floor(min / 60)} h ${pad2(min % 60)}`;
}
const cap = (s) => s.charAt(0).toUpperCase() + s.slice(1);
const hhmm = (d) => `${d.getHours()}h${pad2(d.getMinutes())}`;
function fmtWhen(m, long) {
  const { date } = parseName(m.name);
  if (!date) return "";
  const day = date.toLocaleDateString("fr-FR", long ? { weekday: "long", day: "numeric", month: "long" }
                                                    : { weekday: "short", day: "numeric", month: "short" });
  return `${cap(day)} · ${hhmm(date)}`;
}
// Dans la barre latérale : « Jeudi 12 · 10h30 · 1 h 01 » (le mois est dans le groupe).
function meetingFacts(m) {
  const { date } = parseName(m.name);
  const day = date ? `${cap(date.toLocaleDateString("fr-FR", { weekday: "long" }))} ${date.getDate()} · ${hhmm(date)}` : "";
  return [day, fmtDuration(m.duration_s) || `${m.words} mots`, m.synthese ? "" : "sans synthèse"].filter(Boolean).join(" · ");
}
function groupLabel(date) {
  if (!date) return "Plus ancien";
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const startOfWeek = new Date(today.getTime() - ((now.getDay() + 6) % 7) * 86400000);
  const lastWeek = new Date(startOfWeek.getTime() - 7 * 86400000);
  if (date >= today) return "Aujourd'hui";
  if (date >= new Date(today.getTime() - 86400000)) return "Hier";
  if (date >= startOfWeek) return "Cette semaine";
  if (date >= lastWeek) return "Semaine dernière";
  return cap(date.toLocaleDateString("fr-FR", { month: "long", year: "numeric" }));
}

// --- réunions dans la barre latérale -----------------------------------------------------------

// Groupes repliés ou ouverts par l'utilisateur ; par défaut, les deux plus récents sont ouverts.
let groupState = {};
try { groupState = JSON.parse(localStorage.getItem("groups") || "{}") || {}; } catch (e) { groupState = {}; }
let listFilter = "";
const fold = (s) => (s || "").normalize("NFD").replace(/[\u0300-\u036f]/g, "").toLowerCase();

function onMeetings(items) {
  meetingsList = items;
  renderMeetingList();
}
function renderMeetingList() {
  const box = $("meetings");
  box.replaceChildren();
  const q = fold(listFilter.trim());
  const items = q ? meetingsList.filter((m) => fold(`${meetingTitle(m)} ${m.subject || ""}`).includes(q)) : meetingsList;
  if (!items.length) {
    box.append(el("p", "footnote", q ? "Aucun titre ne correspond. Entrée cherche aussi dans les transcriptions."
                                     : "Tes réunions transcrites apparaîtront ici."));
    return renderViews();
  }
  const groups = [];
  for (const m of items) {
    const g = groupLabel(parseName(m.name).date);
    if (!groups.length || groups.at(-1).label !== g) groups.push({ label: g, items: [] });
    groups.at(-1).items.push(m);
  }
  groups.forEach((g, i) => {
    const open = q || (g.label in groupState ? groupState[g.label] : i < 2 || g.items.some((m) => m.name === currentMeeting));
    const head = el("button", "group-head");
    const list = el("div", "group");
    list.id = `group-${i}`;
    list.hidden = !open;
    head.setAttribute("aria-expanded", open ? "true" : "false");
    head.setAttribute("aria-controls", list.id);
    const count = el("span", "count", open ? "" : `(${g.items.length})`);
    head.append(icon("chevron"), el("span", null, g.label), count);
    head.onclick = () => {
      const now = list.hidden;
      list.hidden = !now;
      head.setAttribute("aria-expanded", now ? "true" : "false");
      count.textContent = now ? "" : `(${g.items.length})`;
      groupState[g.label] = now;
      try { localStorage.setItem("groups", JSON.stringify(groupState)); } catch (e) { /* stockage refusé */ }
    };
    for (const m of g.items) list.append(meetingItem(m));
    box.append(head, list);
  });
  renderViews();
}
function meetingItem(m) {
  const b = el("button", "item");
  b.dataset.name = m.name;
  const title = meetingTitle(m);
  b.title = title;
  const t = el("span", "t");
  t.append(el("span", null, title));
  if (m.confidential) {
    const lock = icon("lock");
    t.append(lock, el("span", "sr-only", "(confidentielle)"));
  }
  b.append(t, el("span", "s", meetingFacts(m)));
  b.onclick = () => openMeeting(m.name);
  return b;
}
$("search-input").addEventListener("input", () => { listFilter = $("search-input").value; renderMeetingList(); });
$("search-input").addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && $("search-input").value) { ev.stopPropagation(); $("search-input").value = ""; listFilter = ""; renderMeetingList(); }
});

// --- réunion passée, comme une note -----------------------------------------------------------

function openMeeting(name) {
  currentMeeting = name;
  meetingData = null;
  showView("history");
  meetingMode(false);
  const item = meetingsList.find((m) => m.name === name) || { name };
  $("meeting-title").textContent = meetingTitle(item);
  $("meeting-sub").textContent = fmtWhen(item, true);
  $("meeting-body").replaceChildren(el("p", "empty", "Ouverture…"));
  $("doc").scrollTop = 0;
  send({ cmd: "meeting", name });
}

function onMeeting(e) {
  if (e.name !== currentMeeting) return;     // une autre a été ouverte entre-temps
  meetingData = e;
  meetingMode(true);
  const item = meetingsList.find((m) => m.name === e.name) || { name: e.name };
  $("meeting-title").textContent = meetingTitle(item);
  $("meeting-sub").textContent = [fmtWhen(item, true), fmtDuration(item.duration_s),
                                  item.confidential ? "confidentielle" : ""].filter(Boolean).join(" · ");
  const n = ((e.qa || "").match(/^### \[/gm) || []).length;
  document.querySelector('#tabs [data-tab="qa"]').textContent = n ? `Questions (${n})` : "Questions";
  const lat = e.session?.latence;
  $("meeting-info").textContent = item.hq
    ? "Transcription haute qualité, refaite après l'appel."
    : "Transcription rapide, faite pendant l'appel. La haute qualité corrige noms et jargon.";
  $("meeting-info").title = lat?.phrases ? `${lat.phrases} phrases · délai médian ${lat.latence_mediane_s} s` : "";
  $("btn-recap").disabled = !!historyRecap;
  const btn = $("btn-hq");
  btn.disabled = !item.audio;
  btn.title = item.audio ? "Refait la transcription avec un modèle plus juste à partir de l'audio (plusieurs minutes)"
                         : "Pas d'audio gardé pour cette réunion (Réglages, Son)";
  btn.textContent = item.hq ? "Retranscrire à nouveau" : "Retranscrire en haute qualité";
  syncMoreMenu();
  renderMeeting();
}

// Voix séparées à la retranscription : « Eux 1 », « Eux 2 »… à nommer (même nom = fusion).
function speakerBar() {
  // Triées par temps de parole (mots) ; les toutes petites (extraits, interjections) repliées.
  const words = new Map(), sample = new Map();
  for (const line of (meetingData.transcript || "").split("\n")) {
    const m = line.match(/^\[\d\d:\d\d:\d\d\]\s+(.+?)\s+:\s(.*)$/);
    if (!m || ["Moi", "Note", "Eux", "Voix"].includes(m[1])) continue;
    const n = m[2].split(/\s+/).length;
    words.set(m[1], (words.get(m[1]) || 0) + n);
    if (n > (sample.get(m[1])?.n || 0)) sample.set(m[1], { n, text: m[2] });
  }
  if (!words.size) return [];
  const total = [...words.values()].reduce((a, b) => a + b, 0);
  const sorted = [...words.entries()].sort((a, b) => b[1] - a[1]);
  const inputs = [];
  const field = ([w, n]) => {
    const box = el("label", "speaker");
    const pct = Math.max(1, Math.round(100 * n / total));
    box.append(el("span", null, `${w} · ${pct} %`));
    const i = el("input", "field");
    i.placeholder = "Nom (facultatif)";
    i.title = `Exemple : « ${sample.get(w).text.slice(0, 160)} »`;
    i.dataset.who = w;
    inputs.push(i);
    box.append(i);
    return box;
  };
  const bar = el("div", "speakers");
  bar.append(el("span", "muted", "Voix de l'appel, séparées après coup. Donne-leur un nom (survole un champ pour un exemple) :"));
  const small = sorted.filter(([, n]) => n / total < 0.03);
  for (const s of sorted.filter(([, n]) => n / total >= 0.03)) bar.append(field(s));
  if (small.length) {
    const more = el("details", "speakers-more");
    more.append(el("summary", null, `${small.length} petite(s) voix (moins de 3 % de la parole : extraits, interjections)`));
    for (const s of small) more.append(field(s));
    bar.append(more);
  }
  const btn = el("button", "btn", "Renommer");
  btn.onclick = () => {
    const mapping = {};
    for (const i of inputs) if (i.value.trim()) mapping[i.dataset.who] = i.value.trim();
    if (Object.keys(mapping).length) send({ cmd: "rename_speakers", name: meetingData.name, mapping,
                                            remember: !!$("settings-form").elements.voices_remember.checked });
  };
  bar.append(btn);
  return [bar];
}

// synthese.md : « # Synthèse : … », puis « _Générée le … par …_ ». Le titre est celui de la
// réunion ; la ligne d'origine passe sous le titre.
function synthParts(md) {
  let lines = (md || "").replace(/\r/g, "").split("\n");
  if (/^#\s/.test(lines[0] || "")) lines = lines.slice(1);
  while (lines.length && !lines[0].trim()) lines.shift();
  let when = "";
  if (/^_.+_$/.test((lines[0] || "").trim())) when = lines.shift().trim().slice(1, -1);
  return { when, body: lines.join("\n") };
}

function transcriptDoc(text) {
  const box = el("div", "transcript-doc");
  text.split("\n").forEach((raw, i) => {
    const m = raw.match(/^\[(\d\d:\d\d:\d\d)\]\s+(.+?)\s+:\s(.*)$/);
    const row = m ? lineEl(m[1], m[2], m[3])
                  : raw.trim() ? el("p", "plain", raw) : null;
    if (!row) return;
    row.dataset.n = i + 1;
    box.append(row);
  });
  if (!box.children.length) box.append(el("p", "empty", "Transcription vide."));
  return box;
}

function renderMeeting() {
  if (!meetingData) return;
  const tabs = $("tabs");
  syncTabs(tabs, tabs.querySelector(`[data-tab="${activeTab}"]`));
  const body = $("meeting-body");
  const item = meetingsList.find((m) => m.name === meetingData.name) || meetingData;
  const head = (sub) => {
    const nodes = [el("h2", "doc-title", meetingTitle(item))];
    if (sub) { const p = el("p", "when"); p.innerHTML = inlineMd(sub); nodes.push(p); }
    return nodes;
  };
  if (activeTab === "synthese" && historyRecap?.name === meetingData.name) {
    const r = historyRecap;
    body.replaceChildren(...head(""), aiProgress(r.model ? `Synthèse en cours avec ${r.model}…` : "Synthèse en cours…", r.text));
  } else if (activeTab === "synthese") {
    const { when, body: md } = synthParts(meetingData.synthese);
    const div = el("div", "md");
    if (meetingData.synthese) div.innerHTML = renderMarkdown(md);
    else {
      div.append(el("p", "empty", "Pas encore de synthèse pour cette réunion."));
      const b = el("button", "btn primary", "Faire la synthèse");
      b.onclick = () => $("btn-recap").click();
      const wrap = el("p", "empty");
      wrap.append(b);
      div.append(wrap);
    }
    body.replaceChildren(...head(when), div);
  } else if (activeTab === "transcript") {
    body.replaceChildren(...head(fmtWhen(item, true)), ...speakerBar(), transcriptDoc(meetingData.transcript || ""));
    if (pendingLine) {
      const row = body.querySelector(`[data-n="${pendingLine}"]`);
      pendingLine = 0;
      if (row) { row.scrollIntoView({ block: "center" }); row.classList.add("found"); }
    }
  } else {
    const div = el("div", "md");
    if (meetingData.qa) div.innerHTML = renderMarkdown(meetingData.qa);
    else div.append(el("p", "empty", "Aucune question posée pendant cette réunion."));
    body.replaceChildren(...head("Questions posées à l'IA pendant la séance"), div);
  }
}
for (const b of $("tabs").children) b.onclick = () => { activeTab = b.dataset.tab; renderMeeting(); $("doc").scrollTop = 0; };
tabKeys($("tabs"));

// Texte de l'IA en attente (synthèse, question sur les réunions, rapport) : squelette tant que
// rien n'est écrit, puis le texte, mis en forme au fil de l'eau.
function aiProgress(status, text) {
  const box = el("div", "recap-progress");
  box.setAttribute("aria-busy", "true");
  box.append(el("p", "recap-status", status));
  if (!text) {
    const sk = el("div", "skeleton");
    sk.setAttribute("aria-hidden", "true");
    for (const w of ["title", 92, 85, 60, "title", 78, 70, "title", 88, 52]) {
      const line = el("div", w === "title" ? "sk-line sk-title" : "sk-line");
      if (w !== "title") line.style.width = `${w}%`;
      sk.append(line);
    }
    box.append(sk);
  } else {
    const md = el("div", "md cursor");
    md.innerHTML = renderMarkdown(text);
    box.append(md);
  }
  return box;
}

function meetingMode(on) {
  // Onglets, export et pied ne concernent qu'une réunion ouverte, pas une recherche.
  $("tabs").hidden = $("export").hidden = $("detail-foot").hidden = !on;
}
function showNoMeeting() {
  currentMeeting = null;
  meetingData = null;
  meetingMode(false);
  $("meeting-title").textContent = "Mes réunions";
  $("meeting-sub").textContent = "";
  $("meeting-body").replaceChildren(el("p", "empty", "Choisis une réunion dans la liste, ou cherche dans toutes tes réunions."));
}

// Le menu « … » reprend les deux actions du pied de la réunion.
function syncMoreMenu() {
  $("menu-recap").disabled = $("btn-recap").disabled;
  $("menu-hq").disabled = $("btn-hq").disabled;
  $("menu-hq").textContent = $("btn-hq").textContent;
}
$("menu-recap").onclick = () => $("btn-recap").click();
$("menu-hq").onclick = () => $("btn-hq").click();

$("btn-delete").onclick = () => {
  if (!meetingData) return;
  const { name } = meetingData;
  ask(`La transcription, la synthèse et l'audio seront effacés définitivement.`,
      () => send({ cmd: "meeting_delete", name }), "Supprimer", null, { title: `Supprimer ${openedLabel()} ?`, danger: true });
};
// Réunion ouverte, pour une question : le sujet est dans la liste, pas dans meetingData ;
// la date distingue les réunions sans titre ni sujet (toutes « Réunion »).
function openedLabel() {
  const item = meetingsList.find((m) => m.name === meetingData.name) || meetingData;
  const when = fmtWhen(item, true).toLowerCase().replace(" · ", " à ");
  return `« ${meetingTitle(item)} »${when ? ` du ${when}` : ""}`;
}
function onMeetingDeleted(e) {
  send({ cmd: "meetings" });
  if (currentMeeting === e.name) showNoMeeting();
}

$("btn-recap").onclick = () => {
  if (!currentMeeting) return;
  $("btn-recap").disabled = true;
  syncMoreMenu();
  historyRecap = { name: currentMeeting, model: "", text: "", frame: 0 };
  activeTab = "synthese";
  renderMeeting();
  send({ cmd: "recap", name: currentMeeting, llm: $("llm").value });
};
$("btn-hq").onclick = () => {
  if (!currentMeeting) return;
  $("btn-hq").disabled = true;
  syncMoreMenu();
  const f = $("settings-form").elements;
  send({ cmd: "retranscribe", name: currentMeeting, voices: !!f.voices.checked, remember: !!f.voices_remember.checked });
};

function retranscribeStart(e) {
  $("meeting-info").textContent = `Retranscription : ${Math.round(e.speech_s / 60)} min de parole, ${e.model}…`;
}
function retranscribeProgress(e) {
  $("meeting-info").textContent = `Retranscription : bloc ${e.done} sur ${e.total}`;
}
function retranscribeEnd(e) {
  if (replaying) return;
  if (e.cancelled) toast(e.error, "info");
  else if (e.error) toast(`Retranscription impossible : ${e.error}`, "error");
  else if (importing) toast(`Transcription terminée (${e.lines} lignes, ${e.seconds} s). Synthèse en cours…`, "info");
  else toast(`Retranscription terminée (${e.lines} lignes, ${e.seconds} s). Pense à refaire la synthèse.`, "warn");
  importing = false;
  send({ cmd: "meetings" });
  if (currentMeeting && (e.dir || "").endsWith(currentMeeting)) send({ cmd: "meeting", name: currentMeeting });
}

// --- menus « Partager » et « … » ----------------------------------------------------------------

const MENUS = [[$("btn-export"), $("export-menu")], [$("btn-more"), $("more-menu")]];
function closeMenus() {
  for (const [b, m] of MENUS) { m.hidden = true; b.setAttribute("aria-expanded", "false"); }
}
for (const [b, m] of MENUS) {
  b.onclick = (ev) => {
    ev.stopPropagation();
    const open = m.hidden;
    closeMenus();
    if (!open) return;
    m.hidden = false;
    b.setAttribute("aria-expanded", "true");
    m.querySelector("button:not(:disabled)")?.focus();
  };
  m.addEventListener("click", closeMenus);
  m.addEventListener("keydown", (ev) => {
    const items = [...m.querySelectorAll("button:not(:disabled)")];
    const i = items.indexOf(document.activeElement);
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      items[(i + (ev.key === "ArrowDown" ? 1 : -1) + items.length) % items.length].focus();
    } else if (ev.key === "Escape" || ev.key === "Tab") {
      if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); }
      closeMenus();
      b.focus();
    }
  });
}
document.addEventListener("click", (ev) => { if (!ev.target.closest(".menu-wrap")) closeMenus(); });

// --- recherche et questions sur toutes les réunions -------------------------------------------

function highlight(text, q) {
  // Surligne les mots cherchés, sans accents ni majuscules ; tout reste échappé.
  const terms = fold(q).split(/\s+/).filter(Boolean);
  const f = fold(text);
  const marks = new Array(text.length).fill(false);
  for (const t of terms) {
    let i = f.indexOf(t);
    while (i >= 0) { for (let k = i; k < i + t.length; k++) marks[k] = true; i = f.indexOf(t, i + 1); }
  }
  let out = "", open = false;
  for (let i = 0; i < text.length; i++) {
    if (marks[i] && !open) { out += "<mark>"; open = true; }
    if (!marks[i] && open) { out += "</mark>"; open = false; }
    out += escapeHtml(text[i]);
  }
  return out + (open ? "</mark>" : "");
}

function askAllButton(q) {
  const box = el("div", "search-ask");
  box.append(el("span", null, "Une question plutôt qu'un mot ? L'IA répond à partir de toutes tes réunions."));
  const b = el("button", "btn primary");
  b.append(icon("sparkle"), document.createTextNode("Demander à l'IA"));
  b.onclick = () => {
    historyPending(q, "L'IA cherche dans tes réunions…");
    send({ cmd: "ask_history", question: q, llm: $("llm").value });
  };
  box.append(b);
  return box;
}

function onSearch(e) {
  showNoMeeting();
  showView("history");
  $("meeting-title").textContent = `Recherche : « ${e.q} »`;
  $("meeting-sub").textContent = `${e.items.length}${e.items.length >= 60 ? "+" : ""} passage(s)`;
  const box = el("div", "hits");
  if (!e.items.length) box.append(el("p", "empty", "Aucun passage ne contient tous ces mots."));
  for (const h of e.items) {
    const b = el("button", "hit");
    b.innerHTML = highlight(h.text, e.q);
    const m = meetingsList.find((x) => x.name === h.meeting) || { name: h.meeting };
    b.append(el("small", null, `${meetingTitle(m)} · ${fmtWhen(m)} · ${h.file}, ligne ${h.line}`));
    b.onclick = () => {
      activeTab = h.file === "synthèse" ? "synthese" : "transcript";
      pendingLine = activeTab === "transcript" ? h.line : 0;
      openMeeting(h.meeting);
    };
    box.append(b);
  }
  $("meeting-body").replaceChildren(askAllButton(e.q), box);
}

// « Demander à l'IA » et « Rapport de la semaine » : squelette dès le clic, puis la réponse
// mise en forme au fil de l'eau, comme une synthèse. L'attente est dans son propre bloc :
// si on ouvre autre chose entre-temps, la réponse ne vient pas l'écraser.
let historyJob = null;      // {root, title, status, text, frame}
function historyPending(title, status) {
  showNoMeeting();
  showView("history");
  const root = el("div");
  $("meeting-body").replaceChildren(root);
  historyJob = { root, title, status, text: "", frame: 0 };
  renderHistoryJob();
}
function renderHistoryJob() {
  const j = historyJob;
  if (!j) return;
  j.frame = 0;
  if (!j.root.isConnected) return;
  $("meeting-title").textContent = j.title;
  j.root.replaceChildren(el("h2", "doc-title", j.title), aiProgress(j.status, j.text));
}
function historyStart(e) {
  if (!historyJob) historyPending(e.question, "");       // page rechargée pendant la réponse
  const j = historyJob;
  j.title = e.question;
  j.status = `L'IA rédige${e.model ? ` (${e.model})` : ""}${e.meetings !== "" ? `, à partir de ${e.meetings} réunion(s)` : ""}…`;
  if (j.root.isConnected) $("meeting-sub").textContent = [e.meetings !== "" ? `${e.meetings} réunion(s) lue(s)` : "", e.model].filter(Boolean).join(" · ");
  renderHistoryJob();
}
function historyChunk(text) {
  const j = historyJob;
  if (!j) return;
  j.text += text;
  // Un rendu par image affichée, pas un par morceau reçu.
  if (!j.frame) j.frame = requestAnimationFrame(renderHistoryJob);
}
function historyEnd(e) {
  let j = historyJob;
  historyJob = null;
  if (!j) {
    if (e.error) toast(e.error, "error");
    if (!e.path) return;
    historyPending("Rapport de la semaine", "");           // rapport sans IA, page rechargée
    j = historyJob;
    historyJob = null;
  }
  cancelAnimationFrame(j.frame);
  if (!j.root.isConnected) {                              // on regarde autre chose
    if (e.refused) return;                                // la raison est déjà dite (message)
    if (e.error && !e.text) return toast(e.error, "error");
    return toast(e.path ? `Rapport prêt, enregistré : ${e.path}` : "Réponse de l'IA prête. Pose la question à nouveau pour la revoir.", "info");
  }
  // « # Rapport : Semaine 46 (…) » puis « _Résumé rédigé par …_ » : titre et origine du texte.
  const text = e.text || "";
  const title = /^#\s+(.+)/.exec(text)?.[1] || j.title;
  const { when, body } = synthParts(text);
  const nodes = [el("h2", "doc-title", title)];
  if (when) { const p = el("p", "when"); p.innerHTML = inlineMd(when); nodes.push(p); }
  const md = el("div", "md");
  md.innerHTML = renderMarkdown(body);
  if (e.refused || (e.error && !text)) md.append(el("p", "lead", e.refused || e.error));
  else if (e.error) md.append(el("p", "err", e.error));
  j.root.replaceChildren(...nodes, md);
  $("meeting-title").textContent = title;
  if (e.path) $("meeting-sub").textContent = `Enregistré : ${e.path}`;
  else if (e.seconds !== undefined && !e.error) $("meeting-sub").textContent += ` · ${String(e.seconds).replace(".", ",")} s`;
}

$("search-form").onsubmit = (ev) => {
  ev.preventDefault();
  const q = $("search-input").value.trim();
  if (!q) return;
  send({ cmd: "search", q });
};
$("btn-weekly").onclick = () => {
  historyPending("Rapport de la semaine", "Lecture des synthèses de la semaine…");
  send({ cmd: "weekly" });
};

// --- import d'un enregistrement (bouton ou glisser-déposer) ----------------------------------
// Le programme lit le fichier sur place d'après son chemin (boîte « Ouvrir » du système, ou
// fichier glissé sur la fenêtre).
let importing = false;
function importPath(path) {
  const name = path.split(/[\\/]/).pop();
  if (!/\.(mp3|m4a|wav|ogg|opus|flac|aac|wma|mp4|mkv|webm|mov|avi|3gp)$/i.test(name))
    return toast(`${name} n'est pas un fichier audio ou vidéo.`);
  const confidential = $("settings-form").elements.confidential.checked;
  send({ cmd: "import", path, voices: true, confidential });
  importing = true;
  toast(`${name} : transcription en cours. La réunion apparaîtra dans la liste.`, "info");
}
$("btn-import").onclick = async () => {
  const path = await window.__TAURI__.core.invoke("pick_import").catch(() => null);
  if (path) importPath(path);
};
// Tauri reçoit les fichiers glissés à la place de la page : il donne leur chemin.
try {
  window.__TAURI__.webview.getCurrentWebview().onDragDropEvent((ev) => {
    if (ev.payload.type !== "drop" || !ev.payload.paths?.length) return;
    if (view === "documents") docImportPaths(ev.payload.paths);      // PDF ou textes
    else importPath(ev.payload.paths[0]);                             // enregistrement à transcrire
  });
} catch (e) { /* glisser-déposer indisponible : le bouton reste */ }

// --- clés des IA gratuites (jamais renvoyées par le programme) ------------------------------

const KEY_HINTS = { GEMINI_API_KEY: "Google · conseillé", OPENROUTER_API_KEY: "Relais si Gemini est saturé",
                    GROQ_API_KEY: "Relais très rapide" };
function onKeys(items) {
  const box = $("keys-list");
  box.replaceChildren();
  for (const k of items) {
    const row = el("div", "r provider");
    const info = el("span", "k");
    info.append(el("b", null, k.label));
    const hint = el("small", null, KEY_HINTS[k.env] || "");
    info.append(hint);
    row.append(icon("key", "lead"), info);
    if (k.set) {
      const actions = el("span", "key-actions");
      const st = el("span", "badge ok", "Enregistrée");
      const rm = el("button", "btn link", "Retirer");
      rm.onclick = () => ask(`Retirer la clé ${k.label} ?`, () => send({ cmd: "keys_save", values: { [k.env]: "" } }), "Retirer");
      actions.append(st, rm);
      row.append(actions);
    } else {
      const a = el("a", null, "obtenir une clé");
      a.href = k.url;
      a.target = "_blank";
      a.rel = "noopener";
      hint.append(document.createTextNode(" · "), a);
      const input = el("input", "field");
      input.type = "password";
      input.autocomplete = "off";
      input.dataset.env = k.env;
      input.placeholder = "Colle ta clé";
      input.setAttribute("aria-label", `Clé ${k.label}`);
      row.append(input);
    }
    box.append(row);
  }
}
$("btn-keys-save").onclick = () => {
  const values = {};
  for (const i of $("keys-list").querySelectorAll("input")) if (i.value.trim()) values[i.dataset.env] = i.value.trim();
  if (!Object.keys(values).length) return toast("Colle au moins une clé.");
  send({ cmd: "keys_save", values });
};

// --- profils de réunion ------------------------------------------------------------------------

const PROFILE_FIELDS = ["subject", "vocabulary", "notes", "name"];
let profiles = {};
function onProfiles(items, selected) {
  profiles = items || {};
  const sel = $("profile");
  const keep = selected ?? sel.value;
  sel.replaceChildren(el("option", null, "Aucun profil"));
  sel.firstChild.value = "";
  for (const name of Object.keys(profiles).sort()) {
    const o = el("option", null, name);
    o.value = name;
    sel.append(o);
  }
  sel.value = profiles[keep] ? keep : "";
  $("btn-profile-delete").hidden = !sel.value;
}
$("profile").onchange = () => {
  const p = profiles[$("profile").value];
  $("btn-profile-delete").hidden = !p;
  if (p) { fillForm(p); remember(); }
};
$("btn-profile-save").onclick = () => ask("Sujet, mots à bien écrire et documents, enregistrés sous ce nom.", (name) => {
  if (!name.trim()) return;
  const form = readForm();
  const values = Object.fromEntries(PROFILE_FIELDS.map((k) => [k, form[k] || ""]));
  send({ cmd: "profile_save", name: name.trim(), values });
  toast(`Profil « ${name.trim()} » enregistré.`, "info");
}, "Enregistrer", $("profile").value || "", { title: "Nom du profil (ex. Point projet)" });
$("btn-profile-delete").onclick = () => {
  const name = $("profile").value;
  if (name) ask(`Supprimer le profil « ${name} » ?`, () => send({ cmd: "profile_delete", name }), "Supprimer");
};

// --- export de la synthèse (ou de l'onglet affiché) --------------------------------------------

function exportText() {
  if (!meetingData) return "";
  return { synthese: meetingData.synthese, transcript: meetingData.transcript, qa: meetingData.qa }[activeTab] || "";
}
function exportName() {
  const kind = { synthese: "synthese", transcript: "transcription", qa: "questions" }[activeTab];
  return `${meetingData.name}_${kind}.${activeTab === "transcript" ? "txt" : "md"}`;
}
// Ce qu'une page n'a pas, fourni par le programme (rust/app/src/bridge.rs) : « Enregistrer
// sous » du système, presse-papiers, navigateur et logiciel de mail.
const bridge = {
  save: (name, text) => window.__TAURI__.core.invoke("save_file", { name, text }),
  copy: (text) => window.__TAURI__.core.invoke("copy_text", { text }),
  open_external: (url) => window.__TAURI__.core.invoke("open_external", { url }),
};
// Un lien vers l'extérieur (« obtenir une clé »…) s'ouvre dans le navigateur du système, pas
// dans la fenêtre.
document.addEventListener("click", (ev) => {
  const a = ev.target.closest && ev.target.closest("a[href]");
  if (!a || !/^(https?:|mailto:)/.test(a.href) || new URL(a.href).origin === location.origin) return;
  ev.preventDefault();
  bridge.open_external(a.href);
});
$("btn-copy").onclick = async () => {
  const text = exportText();
  if (!text) return toast("Rien à copier dans cet onglet.");
  try {
    if (!await bridge.copy(text)) throw new Error("presse-papiers");
    toast("Copié dans le presse-papiers.", "info");
  } catch (e) { toast("Copie impossible.", "error"); }
};
$("btn-download").onclick = () => {
  const text = exportText();
  if (!text) return toast("Rien à enregistrer dans cet onglet.");
  download(exportName(), text);
};
// « Enregistrer sous » du système.
async function download(name, text) {
  try {
    const path = await bridge.save(name, text);
    if (path) toast(`Enregistré : ${path}`, "info");
  } catch (e) { toast(`Enregistrement impossible : ${e.message || e}`, "error"); }
}
let actionsWanted = null;   // "tasks" | "ics" : ce que l'utilisateur a demandé
function onActions(e) {
  if (!e.count) return toast("Aucune action dans la synthèse de cette réunion.");
  if (actionsWanted === "ics") {
    if (!e.ics) return toast("Aucune action n'a d'échéance datée : rien à mettre dans l'agenda.");
    download(`${e.name}_actions.ics`, e.ics);
    toast(`${e.dated} rappel(s) d'agenda (sur ${e.count} actions).`, "info");
  } else {
    download(`${e.name}_actions.md`, e.checklist);
  }
}
$("btn-tasks").onclick = () => { if (meetingData) { actionsWanted = "tasks"; send({ cmd: "actions", name: meetingData.name }); } };
$("btn-ics").onclick = () => { if (meetingData) { actionsWanted = "ics"; send({ cmd: "actions", name: meetingData.name }); } };
function onShareSettings(e) {
  $("share-mode").value = e.mode;
  $("share-path").value = e.path;
  $("share-transcript").checked = !!e.transcript;
}
$("btn-share-save").onclick = () => send({ cmd: "share_save", values: {
  mode: $("share-mode").value, path: $("share-path").value.trim(), transcript: $("share-transcript").checked } });
$("btn-share").onclick = () => {
  if (!meetingData) return;
  if (!$("share-mode").value) {
    toast("Choisis d'abord où partager (Réglages, Partage).");
    showView("settings");
    showSection("partage");
    return;
  }
  ask(`Partager ${openedLabel()} vers ${$("share-path").value} ?`, () => send({ cmd: "share", name: meetingData.name }), "Partager");
};
$("btn-print").onclick = () => { if (meetingData) window.print(); };
$("btn-mail").onclick = () => {
  const text = exportText();
  if (!text) return toast("Rien à envoyer dans cet onglet.");
  // Une adresse mailto trop longue est tronquée par les logiciels de mail : on coupe proprement.
  const max = 1800;
  const body = text.length > max ? text.slice(0, max) + "\n\n[… suite dans le fichier joint ou via « Enregistrer en Markdown »]" : text;
  const item = meetingsList.find((m) => m.name === meetingData.name) || meetingData;
  const url = `mailto:?subject=${encodeURIComponent("Compte rendu : " + meetingTitle(item))}&body=${encodeURIComponent(body)}`;
  bridge.open_external(url);
};

// --- assistant pendant l'appel ------------------------------------------------------------------

$("btn-point").onclick = () => send({ cmd: "point" });
// « Suggérer une réponse » : dans l'assistant et dans Réglages, le même réglage.
for (const id of ["auto", "auto-setting"]) {
  $(id).onchange = () => {
    const on = $(id).checked;
    $("auto").checked = $("auto-setting").checked = on;
    send({ cmd: "auto", on });
  };
}
$("ask-form").onsubmit = (ev) => {
  ev.preventDefault();
  const t = $("ask-input").value.trim();
  if (!t) return;
  send({ cmd: "ask", text: t });
  $("ask-input").value = "";
};
$("note-form").onsubmit = (ev) => {
  ev.preventDefault();
  const t = $("note-input").value.trim();
  if (!t) return;
  send({ cmd: "note", text: t });
  $("note-input").value = "";
};
$("voices-forget").onclick = () => {
  ask("Les voix connues et celles des réunions seront effacées.", () => send({ cmd: "voices_forget" }), "Effacer", null,
      { title: "Oublier toutes les voix ?", danger: true });
};

let listening = false;
function onVoice(e) {
  listening = e.state === "listening";
  const b = $("btn-voice");
  b.classList.toggle("listening", listening);
  b.replaceChildren(e.state === "transcribing" ? document.createTextNode("…") : icon("mic"));
  b.setAttribute("aria-label", listening ? "Envoyer la question dite à voix haute (Alt+V)" : "Poser la question à la voix (Alt+V)");
  b.title = listening ? "Envoyer la question (Alt+V)" : "Poser la question à la voix (Alt+V) ; coupe ton micro dans la visio";
  if (listening) toast("Pose ta question (coupe ton micro dans la visio), puis Alt+V ou le micro pour l'envoyer.", "info");
  if (e.state === "done" && e.text) $("ask-input").placeholder = `« ${e.text.slice(0, 40)} »`;
}
function toggleVoice() {
  if (!["recording", "paused"].includes(state)) return toast("Démarre d'abord la transcription.");
  showLivePane("ia");
  send({ cmd: listening ? "voice_stop" : "voice_start" });
}
$("btn-voice").onclick = toggleVoice;

// Taille du texte : Ctrl + et Ctrl − (ou Ctrl + molette) agrandissent toute la page jusqu'à
// 300 %, Ctrl 0 revient à 100 % ; la taille choisie est gardée d'un lancement à l'autre. La mise
// en page se réorganise (barre latérale par-dessus, assistant en onglet) au lieu de couper.
const ZOOMS = [0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3];
let zoom = 1;
function setZoom(z, announce) {
  zoom = ZOOMS.includes(z) ? z : 1;
  window.__TAURI__?.webview?.getCurrentWebview().setZoom(zoom).catch(() => {});
  try { localStorage.setItem("zoom", String(zoom)); } catch (e) { /* stockage refusé */ }
  if (announce) toast(`Taille du texte : ${Math.round(zoom * 100)} %`, "info");
  $("zoom-pick").value = String(zoom);
  $("zoom-reset").hidden = zoom === 1;
}
// Les mêmes tailles dans les Réglages, pour qui ne connaît pas les raccourcis.
for (const z of ZOOMS) {
  const o = el("option", null, z === 1 ? "100 % (normale)" : `${Math.round(z * 100)} %`);
  o.value = String(z);
  $("zoom-pick").append(o);
}
$("zoom-pick").onchange = () => setZoom(Number($("zoom-pick").value), false);
$("zoom-reset").onclick = () => setZoom(1, true);
function stepZoom(dir) {
  const i = ZOOMS.indexOf(zoom);
  setZoom(ZOOMS[Math.min(ZOOMS.length - 1, Math.max(0, (i < 0 ? 2 : i) + dir))], true);
}
try { const z = Number(localStorage.getItem("zoom")); setZoom(z || 1, false); } catch (e) { setZoom(1, false); }
document.addEventListener("keydown", (ev) => {
  if (!(ev.ctrlKey || ev.metaKey) || ev.altKey) return;
  if (ev.key === "+" || ev.key === "=" || ev.code === "NumpadAdd") stepZoom(1);
  else if (ev.key === "-" || ev.code === "NumpadSubtract") stepZoom(-1);
  else if (ev.key === "0" || ev.code === "Digit0" || ev.code === "Numpad0") setZoom(1, true);
  else return;
  ev.preventDefault();
});
let zoomWheelAt = 0;                       // pavé tactile : un cran par geste, pas cinquante
window.addEventListener("wheel", (ev) => {
  if (!ev.ctrlKey) return;
  ev.preventDefault();
  if (Math.abs(ev.deltaY) < 1 || ev.timeStamp - zoomWheelAt < 250) return;
  zoomWheelAt = ev.timeStamp;
  stepZoom(ev.deltaY < 0 ? 1 : -1);
}, { passive: false });

// Raccourcis : Alt + lettre (Ctrl+N, Ctrl+P… sont déjà pris par la vue web).
const focusLive = (id, pane) => {
  showView("meeting");
  if (!liveShown()) return;
  showLivePane(pane);
  $(id).focus();
};
const SHORTCUTS = {
  v: () => toggleVoice(),
  q: () => focusLive("ask-input", "ia"),
  n: () => focusLive("note-input", "tr"),
  f: () => send({ cmd: "point" }),
  p: () => { if (state === "recording") send({ cmd: "pause" }); else if (state === "paused") send({ cmd: "resume" }); },
  h: () => { if (!sidebarShown()) toggleSidebar(); $("search-input").focus(); },
  c: () => showView(view === "camera" ? "meeting" : "camera"),
  a: () => camToggle(),
  r: () => showView(view === "settings" ? "meeting" : "settings"),
  s: () => toggleSidebar(),
};
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") {
    if (document.querySelector("dialog[open]")) return;      // la fenêtre se ferme d'elle-même
    closeMenus();
    closeOverlay();
    return;
  }
  if (ev.altKey && !ev.ctrlKey && !ev.metaKey && SHORTCUTS[ev.key.toLowerCase()]) {
    ev.preventDefault();
    SHORTCUTS[ev.key.toLowerCase()]();
  }
});

showNoMeeting();
connect();
