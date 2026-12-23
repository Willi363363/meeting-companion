"use strict";
// Écran Documents : PDF convertis en texte par le programme (rust/crates/mc-core/src/
// documents.rs), donnés à l'IA pour faire les exercices demandés. Les documents cochés
// servent aussi aux questions posées pendant une réunion.

let docItems = [];
let docTurns = [];        // échanges terminés {q, a}, renvoyés à l'IA (suite, corrections)
let docPending = null;    // réponse en cours {q, a, slot, status, text, frame, meta}
let docLoaded = false;

function docOpened() {
  if (!docLoaded) send({ cmd: "documents" });
  docLoaded = true;
  docUpdateAi();
}

function docUpdateAi() {
  const name = $("llm")?.selectedOptions?.[0]?.textContent || "l'IA par défaut";
  $("doc-ai").textContent = `Répond avec ${name} (Réglages › IA).`;
  $("doc-confidential").hidden = !$("settings-form").elements.confidential?.checked;
}

function docHandle(e) {
  switch (e.type) {
    case "documents": docLoaded = true; docItems = e.items || []; return docRender();
    case "doc_text": return docShowText(e);
    case "doc_start": return docStart(e);
    case "doc_chunk": return docChunk(e.text);
    case "doc_end": return docEnd(e);
  }
}

// --- liste --------------------------------------------------------------------------------------

function docRender() {
  const active = docItems.filter((d) => d.active).length;
  $("doc-count").textContent = docItems.length ? `${active} sur ${docItems.length} donné${active > 1 ? "s" : ""} à l'IA` : "";
  const box = $("doc-list");
  if (!docItems.length) {
    box.replaceChildren(el("p", "empty", "Aucun document pour l'instant : importe un PDF."));
    return;
  }
  box.replaceChildren(...docItems.map((d) => {
    const row = el("div", "r doc-row");
    const k = el("span", "k");
    k.append(el("b", null, d.name));
    k.append(el("small", null, [d.pages > 1 ? `${d.pages} pages` : "", `${d.words} mots`, `ajouté le ${d.added}`]
      .filter(Boolean).join(" · ")));
    const end = el("span", "row-end");
    const view = el("button", "btn link", "Voir le texte");
    view.onclick = () => send({ cmd: "doc_text", name: d.name });
    const del = el("button", "btn link danger", "Retirer");
    del.setAttribute("aria-label", `Retirer ${d.name}`);
    del.onclick = () => ask(`La version texte de « ${d.name} » sera effacée de l'appli. Ton PDF d'origine n'est pas touché.`,
      () => send({ cmd: "doc_delete", name: d.name }), "Retirer", null, { title: "Retirer ce document ?", danger: true });
    const lab = el("label", "switch-label");
    const sw = el("input", "switch");
    sw.type = "checkbox";
    sw.setAttribute("role", "switch");
    sw.checked = d.active;
    sw.onchange = () => send({ cmd: "doc_active", name: d.name, on: sw.checked });
    lab.append("Donné à l'IA", sw);
    end.append(view, del, lab);
    row.append(icon("file", "lead"), k, end);
    return row;
  }));
}

function docImportPaths(paths) {
  for (const path of paths) {
    const name = path.split(/[\\/]/).pop();
    if (!/\.(pdf|txt|md|markdown)$/i.test(name)) { toast(`${name} n'est pas un PDF ni un fichier texte.`); continue; }
    send({ cmd: "doc_import", path });
    toast(`${name} : conversion en texte…`, "info");
  }
}
$("doc-import").onclick = async () => {
  const path = await window.__TAURI__.core.invoke("pick_document").catch(() => null);
  if (path) docImportPaths([path]);
};

// --- texte d'un document ------------------------------------------------------------------------

let docShown = null;
function docShowText(e) {
  docShown = e;
  $("doc-text-title").textContent = e.name;
  $("doc-text-body").textContent = e.text;
  $("doc-text").showModal();
}
$("doc-text-close").onclick = () => $("doc-text").close();
$("doc-text-copy").onclick = async () => {
  if (docShown && await bridge.copy(docShown.text).catch(() => false)) toast("Texte copié.", "info");
};
$("doc-text-save").onclick = () => {
  if (docShown) download(docShown.name.replace(/\.[^.]+$/, "") + ".txt", docShown.text);
};

// --- demande à l'IA : comme l'assistant d'une réunion (bulle, squelette, texte au fil de l'eau) ---

function docAsk() {
  const q = $("doc-question").value.trim();
  if (!q) return toast("Écris ta demande : « Fais l'exercice 2 », par exemple.");
  if (docPending) return toast("Une réponse est déjà en cours.");
  if (!docItems.some((d) => d.active)) return toast("Aucun document donné à l'IA : importe un PDF, ou coche un document.");
  docBubble(q, "L'IA lit les documents…");
  $("doc-send").disabled = true;
  $("doc-question").value = "";
  send({ cmd: "doc_ask", question: q, turns: docTurns, llm: $("llm").value });
}
$("doc-form").onsubmit = (ev) => { ev.preventDefault(); docAsk(); };
$("doc-question").addEventListener("keydown", (ev) => {
  if (ev.key === "Enter" && (ev.ctrlKey || ev.metaKey)) { ev.preventDefault(); docAsk(); }
});
$("doc-new").onclick = () => {
  docTurns = [];
  $("doc-chat").replaceChildren();
  $("doc-new").hidden = true;
  $("doc-question").focus();
};

// Question en bulle, puis la réponse en attente : squelette jusqu'au premier mot.
function docBubble(q, status) {
  const box = $("doc-chat");
  const qn = el("div", "q", q);
  const a = el("div", "a");
  const slot = el("div");
  const meta = el("div", "meta");
  a.append(slot, meta);
  box.append(qn, a);
  docPending = { q, a, slot, meta, status, text: "", frame: 0 };
  docRenderPending(docPending);
  qn.scrollIntoView({ block: "start", behavior: "smooth" });
}
function docRenderPending(p) {
  p.frame = 0;
  p.slot.replaceChildren(aiProgress(p.status, p.text));
}

function docStart(e) {
  if (!docPending) docBubble(e.question, "");            // page rechargée pendant la réponse
  const p = docPending;
  p.status = `${e.model} lit ${(e.docs || []).join(", ") || "les documents"}…`;
  p.meta.textContent = [(e.docs || []).join(", "), e.model].filter(Boolean).join(" · ");
  if (!p.text) {
    const st = p.slot.querySelector(".recap-status");
    if (st) st.textContent = p.status;                    // le squelette garde son animation
  }
}
function docChunk(text) {
  const p = docPending;
  if (!p) return;
  p.text += text;
  if (!p.frame) p.frame = requestAnimationFrame(() => docRenderPending(p));
}
function docEnd(e) {
  const p = docPending;
  docPending = null;
  $("doc-send").disabled = false;
  if (!p) { if (e.error) toast(e.error, "error"); return; }
  cancelAnimationFrame(p.frame);
  const text = e.text || p.text;
  const md = el("div", "md");
  md.innerHTML = renderMarkdown(text);
  p.slot.replaceChildren(...(text ? [md] : []));
  if (e.error) {
    p.slot.append(el("div", "err", e.error));
    if (!$("doc-question").value) $("doc-question").value = p.q;   // redemander sans tout retaper
    return;
  }
  if (e.seconds != null) p.meta.textContent += ` · ${String(e.seconds).replace(".", ",")} s`;
  const copy = el("button", "btn link", "Copier la réponse");
  copy.onclick = async () => { if (await bridge.copy(text).catch(() => false)) toast("Réponse copiée.", "info"); };
  const save = el("button", "btn link", "Enregistrer…");
  save.onclick = () => download("reponse.md", `# ${p.q}\n\n${text}\n`);
  const row = el("div", "loop-actions");
  row.append(copy, save);
  p.a.append(row);
  docTurns.push({ q: p.q, a: text });
  $("doc-new").hidden = false;
}

document.addEventListener("change", (ev) => {
  if (ev.target.id === "llm" || ev.target.name === "confidential") docUpdateAi();
});
