// Vue « Caméra » : créer une boucle vidéo (enregistrer, choisir sa vignette, suivre
// l'analyse) et la diffuser comme webcam. Utilise $, el, icon, send, ask et toast d'app.js ;
// les événements cam_* arrivent par camHandle().
"use strict";

const CAM_STEPS = ["record", "detect", "clean", "build", "verify"];
let camJob = "idle";
let camLoops = [];
let camHasCaptures = false;
let camCaptures = [];          // enregistrements bruts (vidéo entière)
let camPlaying = null;          // diffusion en cours : {mode: "live"|"loop", name}
let camAbsence = null;          // boucle des absences (nom de fichier)
let camWebcam = false;          // une vraie webcam est branchée
let camStatusTimer = null;
let camPollTimer = null;
let camPendingSeen = "", camPendingToast = "";
let camBusyText = "";           // commande en attente de réponse (« Activation… »)

function camHandle(e) {
  switch (e.type) {
    case "cam_job": return camSetJob(e.job);
    case "cam_log": return camLog(e.text);
    case "cam_tiles": return camTiles(e);
    case "cam_done": return camDone(e.loop);
    case "cam_error": return camError(e.text);
    case "cam_library": return camLibrary(e);
    case "cam_status": return camStatus(e);
    case "cam_doctor": return camDoctor(e);
  }
}

function camHello(snap) {
  const sel = $("cam-seconds");
  if (!sel.options.length) {
    const saved = Number(camSaved().seconds) || 600;
    for (const s of snap.durations) {
      const o = el("option", null, (s < 60 ? `${s} secondes` : `${s / 60} minute${s >= 120 ? "s" : ""}`) + (s === 600 ? " (conseillé)" : ""));
      o.value = s;
      sel.append(o);
    }
    sel.value = snap.durations.includes(saved) ? saved : snap.durations[0];
  }
  $("cam-label").textContent = snap.label;
  camSetJob(snap.job);
  if (snap.tiles) camTiles(snap.tiles);
  send({ cmd: "cam_library" });
  send({ cmd: "cam_status" });
  send({ cmd: "cam_doctor" });
}

function camSaved() {
  try { return JSON.parse(localStorage.getItem("camera") || "{}"); } catch (e) { return {}; }
}
function camSave(o) {
  try { localStorage.setItem("camera", JSON.stringify(o)); } catch (e) { /* stockage refusé */ }
}

// Diffusion en cours : son état suit aussi depuis la réunion (en-tête, barre latérale),
// même si elle est pilotée depuis un terminal (meeting-companion away / back).
function camPoll(on, fast = false) {
  // Toutes les 5 s ; chaque seconde pendant qu'une bascule attend ta pose.
  const every = fast ? 1000 : 5000;
  if (camPollTimer && (!on || camPollTimer.every !== every)) { clearInterval(camPollTimer.id); camPollTimer = null; }
  if (on && !camPollTimer) camPollTimer = { every, id: setInterval(() => send({ cmd: "cam_status" }), every) };
}

// Vue ouverte : état de la diffusion rafraîchi (une appli peut fermer la caméra).
function camOpened() {
  send({ cmd: "cam_status" });
  send({ cmd: "cam_library" });
  clearInterval(camStatusTimer);
  camStatusTimer = setInterval(() => {
    if ($("camera-view").hidden) return clearInterval(camStatusTimer);
    send({ cmd: "cam_status" });
  }, 5000);
}

// --- préparation d'une boucle ---------------------------------------------------------------

function camSetJob(job) {
  camJob = job;
  const busy = job !== "idle";
  $("cam-form").hidden = busy;
  $("cam-reuse").hidden = busy || !camHasCaptures;
  $("cam-progress").hidden = !busy;
  $("cam-finish").hidden = job !== "record";
  $("cam-choose").hidden = job !== "choose";
  renderRecordings();                     // « Faire la boucle » : seulement au repos
  if (job === "record") $("cam-log").replaceChildren();
  const current = job === "choose" ? CAM_STEPS.indexOf("detect") : CAM_STEPS.indexOf(job);
  for (const li of $("cam-steps").children) {
    const i = CAM_STEPS.indexOf(li.dataset.step);
    li.className = i < current ? "done" : i === current ? "current" : "";
    if (i === current) li.setAttribute("aria-current", "step");
    else li.removeAttribute("aria-current");
  }
}

function camLog(text) {
  const box = $("cam-log");
  box.append(el("div", "", text));
  box.scrollTop = box.scrollHeight;
}

function camTiles(e) {
  camSetJob("choose");
  $("cam-choose").querySelector("img")?.remove();
  if (e.preview) {
    const img = el("img");
    img.alt = "Capture avec les vignettes encadrées et numérotées";
    img.src = `/camera/${encodeURIComponent(e.preview)}?v=${Date.now()}`;
    $("cam-choose").insertBefore(img, $("cam-tiles"));
  }
  const box = $("cam-tiles");
  box.replaceChildren(el("span", "", "Vignette n°"), ...e.tiles.map((t, i) => {
    const b = el("button", "btn" + (i === 0 ? " primary" : ""), `${i + 1}`);
    b.type = "button";
    b.title = `${t.width}×${t.height}` + (t.overlay_trimmed ? ", nom incrusté retiré" : "");
    b.setAttribute("aria-label", `Vignette ${i + 1} (${b.title})`);
    b.onclick = () => send({ cmd: "cam_pick", index: i });
    return b;
  }));
}

function camDone(loop) {
  if (!loop) return;
  toast(loop.verified ? `Boucle prête (${camDuration(loop.duration)}). Choisis-la pour tes absences.`
    : "Boucle créée, mais certains contrôles ont échoué : regarde l'aperçu avant de la diffuser.",
    loop.verified ? "info" : "warn");
}

function camError(text) {
  camIdle();
  camLog(`Erreur : ${text}`);
  toast(text, "error");
  // Reste affichée : la zone de progression disparaît avec le travail.
  const box = $("cam-job-error");
  box.replaceChildren(el("b", null, "La boucle n'a pas pu être créée."), el("span", null, text));
  box.hidden = false;
  renderLoops();
}

function camSourceChanged() {
  const screen = $("cam-form").elements.source.value === "screen";
  $("cam-region-row").hidden = !screen;
  $("cam-tips-screen").hidden = !screen;
  $("cam-tips-cam").hidden = screen;
  $("cam-source-hint").textContent = screen ? "Capture de l'écran pendant un appel : ta vignette telle que les autres la voient"
                                            : "Ta webcam, hors appel";
}
$("cam-form").onchange = camSourceChanged;
$("cam-form").onsubmit = (ev) => {
  ev.preventDefault();
  const f = $("cam-form").elements;
  const o = { source: f.source.value, seconds: Number(f.seconds.value), region: f.region.checked };
  camSave(o);
  $("cam-job-error").hidden = true;
  send({ cmd: "cam_record", ...o });
  camSetJob("record");
};
$("cam-from").onclick = () => {
  const name = $("cam-captures").value;
  if (!name) return;
  $("cam-job-error").hidden = true;
  send({ cmd: "cam_from", name });
  $("cam-log").replaceChildren();
  camSetJob("detect");
};
$("cam-finish").onclick = () => send({ cmd: "cam_finish" });
$("cam-cancel").onclick = () => {
  const cancel = () => send({ cmd: "cam_cancel" });
  if (camJob === "choose") cancel();
  else ask("Abandonner la préparation de cette boucle ?", cancel, "Abandonner", null, { danger: true });
};
{
  const saved = camSaved();
  if (saved.source) {
    const r = $("cam-form").querySelector(`input[name="source"][value="${saved.source}"]`);
    if (r) r.checked = true;
  }
  $("cam-form").elements.region.checked = !!saved.region;
  camSourceChanged();
}

// --- bibliothèque et diffusion ----------------------------------------------------------------

function camDuration(s) {
  if (!s) return "";
  return s < 90 ? `${Math.round(s)} s` : `${Math.round(s / 60)} min`;
}

// « capture_2026-10-25_14h03.loop.mp4 » → « Samedi 25 oct., 14h03 »
function camTitle(name) {
  const m = name.match(/(\d{4})-(\d{2})-(\d{2})_(\d{2})h(\d{2})/);
  if (!m) return name;
  const d = new Date(+m[1], +m[2] - 1, +m[3]);
  const day = d.toLocaleDateString("fr-FR", { weekday: "long", day: "numeric", month: "short" });
  return `${day.charAt(0).toUpperCase() + day.slice(1)}, ${+m[4]}h${m[5]}`;
}

function camLibrary(e) {
  camLoops = e.loops;
  camCaptures = e.captures;
  camHasCaptures = e.captures.length > 0;
  $("cam-captures").replaceChildren(...e.captures.map((c) => {
    const o = el("option", "", `${camTitle(c.name)} · ${c.source === "cam" ? "webcam" : "écran"}`
      + (c.has_loop ? " (boucle déjà faite)" : ""));
    o.value = c.name;
    return o;
  }));
  $("cam-reuse").hidden = camJob !== "idle" || !camHasCaptures;
  camFillAbsence();
  renderLoops();
  renderRecordings();
}

// « Pendant mes absences » : la boucle montrée quand on s'absente.
function camFillAbsence() {
  const sel = $("cam-absence");
  if (!camLoops.length) {
    const o = el("option", "", "Aucune boucle pour l'instant");
    o.value = "";
    sel.replaceChildren(o);
    sel.disabled = true;
    return;
  }
  sel.disabled = false;
  sel.replaceChildren(...(camAbsence ? [] : [Object.assign(el("option", "", "À choisir"), { value: "" })]),
    ...camLoops.map((l) => Object.assign(el("option", "", camTitle(l.name)), { value: l.name })));
  sel.value = camAbsence || "";
}
$("cam-absence").onchange = () => { if ($("cam-absence").value) send({ cmd: "cam_absence", name: $("cam-absence").value }); };

// Enregistrements bruts (la vidéo entière) : aperçu, ou refaire la boucle sans refilmer.
function renderRecordings() {
  $("cam-recordings-section").hidden = !camCaptures.length;
  $("cam-recordings").replaceChildren(...camCaptures.map((c) => {
    const title = camTitle(c.name);
    const card = el("article", "loop");
    card.setAttribute("aria-label", `Enregistrement du ${title}`);
    const thumb = el("button", "loop-thumb");
    thumb.setAttribute("aria-label", `Regarder l'enregistrement du ${title}`);
    thumb.onclick = () => camPreview(c, true);
    thumb.append(icon("video"));
    const play = el("span", "play");
    play.append(icon("play"));
    thumb.append(play);
    const meta = el("div", "loop-meta");
    meta.append(el("b", null, title));
    meta.append(el("small", null, [c.source === "cam" ? "webcam" : "vignette de visio",
                                   `${(c.size / 1e6).toFixed(0)} Mo`].join(" · ")));
    if (c.has_loop) meta.append(el("small", "ok", "Boucle faite"));
    const actions = el("div", "loop-actions");
    const redo = el("button", "btn link", c.has_loop ? "Refaire la boucle" : "Faire la boucle");
    redo.disabled = camJob !== "idle";
    redo.title = redo.disabled ? "Une boucle est déjà en préparation" : "Sans refilmer : à partir de cette vidéo";
    redo.onclick = () => {
      $("cam-job-error").hidden = true;
      send({ cmd: "cam_from", name: c.name });
      $("cam-log").replaceChildren();
      camSetJob("detect");
    };
    actions.append(redo);
    meta.append(actions);
    card.append(thumb, meta);
    return card;
  }));
}

function renderLoops() {
  const box = $("cam-loops");
  if (!camLoops.length) {
    box.replaceChildren(el("p", "empty", "Aucune boucle pour l'instant : crée-en une ci-dessous, en t'enregistrant quelques minutes."));
    return;
  }
  box.replaceChildren(...camLoops.map((l) => {
    const on = camPlaying?.mode === "loop" && l.name === camPlaying.name;
    const chosen = l.name === camAbsence;
    const title = camTitle(l.name);
    const card = el("article", "loop" + (on ? " playing" : ""));
    card.setAttribute("aria-label", `Boucle du ${title}`);
    const thumb = el("button", "loop-thumb");
    thumb.setAttribute("aria-label", `Aperçu de la boucle du ${title}`);
    thumb.onclick = () => camPreview(l);
    if (l.thumb || l.sheet) {
      const img = el("img");
      img.src = `/camera/${encodeURIComponent(l.thumb || l.sheet)}`;
      img.alt = "";
      img.loading = "lazy";
      img.onerror = () => img.replaceWith(icon("person"));       // aperçu introuvable : silhouette
      thumb.append(img);
    } else thumb.append(icon("person"));
    const play = el("span", "play");
    play.append(icon("play"));
    thumb.append(play);
    const meta = el("div", "loop-meta");
    meta.append(el("b", null, title));
    meta.append(el("small", null, [camDuration(l.duration), l.source === "cam" ? "webcam" : "vignette de visio",
                                   `${(l.size / 1e6).toFixed(0)} Mo`].filter(Boolean).join(" · ")));
    meta.append(l.verified === true ? el("small", "ok", "Vérifiée image par image")
      : l.verified === false ? el("small", "warn", `À regarder : ${l.failed.join(", ")}`)
      : el("small", null, "Non vérifiée"));
    if (chosen) meta.append(el("span", on ? "badge rec" : "badge blue", on ? "Diffusée : tu es absent" : "Pour mes absences"));
    const actions = el("div", "loop-actions");
    if (!chosen) {
      const pick = el("button", "btn link", "Choisir pour mes absences");
      pick.onclick = () => send({ cmd: "cam_absence", name: l.name });
      actions.append(pick);
    }
    const del = el("button", "btn link danger", "Supprimer");
    del.disabled = on;
    del.setAttribute("aria-label", `Supprimer la boucle du ${title}`);
    del.onclick = () => {
      ask(`Supprimer la boucle du ${title} ?`, () => send({ cmd: "cam_delete", name: l.name }), "Supprimer", null, { danger: true });
    };
    actions.append(del);
    meta.append(actions);
    card.append(thumb, meta);
    return card;
  }));
}

function camStatus(e) {
  camIdle();
  const p = e.playing;
  camPlaying = p ? { mode: p.mode, name: p.name } : null;
  camAbsence = e.absence;
  camWebcam = !!e.webcam_found;
  const live = p?.mode === "live", away = p?.mode === "loop";
  // Bascule demandée mais pas encore faite : la coupure attend que ta pose soit celle de la boucle.
  const pending = p?.pending === "loop"
    ? "Bascule dès que tu prends la pose de ta boucle : regarde ton écran comme pendant l'enregistrement, sans bouger."
    : p?.pending === "live"
    ? "Retour dès que ta pose rejoint celle de ta boucle : regarde ton écran comme pendant l'enregistrement."
    : "";
  const state = $("cam-state");
  state.hidden = !p;
  state.className = away ? "badge warn" : "badge blue";
  state.textContent = away ? "Absent : ta boucle" : "En direct";
  $("cam-status-sub").textContent = pending || (live
    ? (e.absence ? "Les autres voient ta webcam en direct. « Je m'absente » passe sur ta boucle, sans coupure."
                 : "Les autres voient ta webcam en direct. Crée une boucle ci-dessous pour pouvoir t'absenter.")
    : away ? `Les autres voient ta boucle (${camTitle(p.name)}).` + (e.webcam_found ? " « Je suis de retour » revient sur ta webcam." : "")
    : e.webcam_found ? "Éteinte. Active-la : ta webcam en direct, puis ta boucle quand tu t'absentes."
    : e.absence ? `Aucune webcam trouvée (${e.webcam}) : tu peux diffuser ta boucle seule.`
    : `Aucune webcam trouvée (${e.webcam}), et pas encore de boucle à diffuser.`);
  // Message seulement si l'attente dure (encore là au relevé suivant, 1 s après).
  if (pending && pending === camPendingSeen && pending !== camPendingToast) toast(pending, "info");
  camPendingToast = pending && pending === camPendingSeen ? pending : pending ? camPendingToast : "";
  camPendingSeen = pending;
  const sw = $("cam-on");
  sw.checked = !!p;
  sw.disabled = !p && !e.webcam_found && !e.absence;
  sw.setAttribute("aria-label", e.webcam_found ? "Ma caméra" : "Diffuser ma boucle");
  $("cam-status-text").textContent = e.webcam_found ? "Ma caméra" : "Ma boucle comme caméra";
  $("cam-unload-row").hidden = !e.exists || !!p;
  // Partout ailleurs : barre latérale et en-tête de la réunion.
  $("cam-badge").hidden = !p;
  $("cam-badge").className = away ? "badge warn" : "badge blue";
  $("cam-badge").textContent = away ? "Absent" : "En direct";
  for (const t of document.querySelectorAll(".cam-toggle")) {
    t.hidden = !p || (live && !e.absence) || (away && !e.webcam_found);
    t.classList.toggle("away", away);
    t.querySelector("span").textContent = away ? "Je suis de retour" : "Je m'absente";
    t.replaceChildren(icon(away ? "play" : "away"), t.querySelector("span"));
  }
  camPoll(!!p, !!pending);
  camFillAbsence();
  renderLoops();
}
// « Je m'absente » / « Je suis de retour », depuis la barre d'outils ou Alt+A.
function camToggle() {
  if (!camPlaying) return toast("Active d'abord ta caméra (Caméra, dans la barre latérale).");
  const back = camPlaying.mode === "loop";
  camBusy(back ? "cam_back" : "cam_away", back ? "Retour en direct…" : "Passage sur ta boucle…");
}
for (const t of document.querySelectorAll(".cam-toggle")) t.onclick = camToggle;

// Le temps de la réponse (mot de passe administrateur la première fois, ouverture de la
// webcam) : commandes occupées et message, pour qu'on voie qu'il se passe quelque chose.
function camBusy(cmd, text) {
  camBusyText = text;
  $("cam-on").disabled = true;
  for (const t of document.querySelectorAll(".cam-toggle")) { t.disabled = true; t.querySelector("span").textContent = text; }
  $("cam-status-sub").textContent = text;
  send({ cmd });
}
function camIdle() {
  if (!camBusyText) return;
  camBusyText = "";
  $("cam-on").disabled = false;
  for (const t of document.querySelectorAll(".cam-toggle")) {
    t.disabled = false;
    t.querySelector("span").textContent = camPlaying?.mode === "loop" ? "Je suis de retour" : "Je m'absente";
  }
}
$("cam-on").onchange = () => {
  if (!$("cam-on").checked) return send({ cmd: "cam_stop_play" });
  if (camWebcam) camBusy("cam_live", "Activation… (mot de passe administrateur demandé la première fois)");
  else if (camAbsence) camBusy("cam_away", "Activation de ta boucle…");
  else { $("cam-on").checked = false; toast("Crée d'abord une boucle."); }
};
$("cam-unload").onclick = () => {
  ask("Ferme-la d'abord dans l'appli de visio. Le mot de passe administrateur est demandé.", () => send({ cmd: "cam_unload" }),
      "Retirer", null, { title: "Retirer la caméra virtuelle ?" });
};
$("cam-refresh").onclick = () => { send({ cmd: "cam_library" }); send({ cmd: "cam_status" }); send({ cmd: "cam_doctor" }); };

function camDoctor(e) {
  $("cam-backend").textContent = e.backend ? `Capture de l'écran : ${e.backend}.` : "";
  const missing = e.checks.filter((c) => !c.ok && c.required);
  const box = $("cam-doctor");
  box.hidden = !missing.length;
  if (e.supported === false) {         // Windows : rien à installer, la caméra n'y est pas encore
    box.replaceChildren(el("b", "", "Caméra pas encore disponible"), el("div", "", missing[0]?.fix || ""));
    return;
  }
  box.replaceChildren(el("b", "", "Il manque des éléments pour la caméra :"),
    ...missing.map((c) => el("div", "", `${c.label}${c.fix ? ` : ${c.fix}` : ""}`)),
    el("small", "", "Puis relance l'appli. Le détail : meeting-companion diagnostic dans un terminal."));
}

// Le lecteur vidéo de WebKitGTK (GStreamer) ne lit pas les adresses app:// de l'appli
// (« Aucun gestionnaire d'URI implémenté pour app ») : la page charge la boucle (quelques Mo)
// et la lui donne en blob:, qu'il sait lire.
let camPreviewUrl = null;
async function camPreview(l, raw = false) {
  $("cam-preview-title").textContent = `${raw ? "Enregistrement" : "Aperçu"} : ${camTitle(l.name)}`;
  // Une capture d'écran brute est déjà en miroir (ton aperçu de visio) : pas de second retournement.
  const unflip = raw && l.source !== "cam";
  $("cam-preview").classList.toggle("unflip", unflip);
  $("cam-preview-note").textContent = raw
    ? `Vidéo filmée en entier${unflip ? ", telle quelle" : " (en miroir)"}. Chargement de ${(l.size / 1e6).toFixed(0)} Mo…`
    : "Vue comme dans ton aperçu de visio (en miroir). Les autres te voient à l'endroit.";
  const v0 = $("cam-video");
  v0.loop = !raw;
  v0.controls = raw;
  $("cam-preview").showModal();
  try {
    const r = await fetch(`/camera/${encodeURIComponent(l.name)}`);
    if (!r.ok) throw new Error(`${r.status}`);
    const blob = await r.blob();
    if (!$("cam-preview").open) return;                 // fermé pendant le chargement
    camPreviewUrl = URL.createObjectURL(blob);
    const v = $("cam-video");
    v.src = camPreviewUrl;
    v.play().catch(() => { /* lecture refusée : les contrôles restent */ });
    if (raw) $("cam-preview-note").textContent = `Vidéo filmée en entier${unflip ? ", telle quelle" : " (en miroir)"}.`;
  } catch (e) {
    $("cam-preview").close();
    toast(`Aperçu impossible : ${e.message || e}`, "error");
  }
}
$("cam-preview-close").onclick = () => $("cam-preview").close();
$("cam-preview").onclose = () => {
  const v = $("cam-video");
  v.pause(); v.removeAttribute("src"); v.load();
  if (camPreviewUrl) { URL.revokeObjectURL(camPreviewUrl); camPreviewUrl = null; }
};
