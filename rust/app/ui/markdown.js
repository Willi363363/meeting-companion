// Rendu Markdown minimal et SÛR pour les réponses de l'IA.
// Tout le texte est d'abord échappé (aucune balise HTML venue de l'IA n'est
// interprétée), puis on reconnaît : titres, listes, tableaux, citations,
// **gras**, *italique*, `code`. Pas de liens ni d'images : rien à exploiter.
"use strict";

function escapeHtml(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
          .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}

function inlineMd(s) {
  return escapeHtml(s)
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[\s(])[*_]([^*_\s][^*_]*)[*_](?=$|[\s.,;:!?)])/g, "$1<em>$2</em>");
}

function renderMarkdown(src) {
  const lines = (src || "").replace(/\r/g, "").split("\n");
  const out = [];
  let list = null;      // "ul" | "ol" | null
  let para = [];
  const flushPara = () => { if (para.length) { out.push("<p>" + para.map(inlineMd).join("<br>") + "</p>"); para = []; } };
  const closeList = () => { if (list) { out.push(`</${list}>`); list = null; } };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const t = line.trim();
    let m;
    if (!t) { flushPara(); closeList(); continue; }
    if ((m = t.match(/^(#{1,4})\s+(.*)$/))) {
      flushPara(); closeList();
      const n = Math.min(m[1].length + 1, 4);
      out.push(`<h${n}>${inlineMd(m[2])}</h${n}>`);
      continue;
    }
    if (t.startsWith("|") && i + 1 < lines.length && /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(lines[i + 1])) {
      flushPara(); closeList();
      const cells = (r) => r.trim().replace(/^\||\|$/g, "").split("|").map((c) => inlineMd(c.trim()));
      let html = "<table><thead><tr>" + cells(t).map((c) => `<th>${c}</th>`).join("") + "</tr></thead><tbody>";
      i += 2;
      while (i < lines.length && lines[i].trim().startsWith("|")) {
        html += "<tr>" + cells(lines[i]).map((c) => `<td>${c}</td>`).join("") + "</tr>";
        i++;
      }
      i--;
      out.push(html + "</tbody></table>");
      continue;
    }
    if ((m = t.match(/^[-*•]\s+(.*)$/)) || (m = t.match(/^\d+[.)]\s+(.*)$/))) {
      flushPara();
      const kind = /^\d/.test(t) ? "ol" : "ul";
      if (list !== kind) { closeList(); out.push(`<${kind}>`); list = kind; }
      out.push(`<li>${inlineMd(m[1])}</li>`);
      continue;
    }
    if ((m = t.match(/^>\s?(.*)$/))) {
      flushPara(); closeList();
      out.push(`<blockquote>${inlineMd(m[1])}</blockquote>`);
      continue;
    }
    closeList();
    para.push(t);
  }
  flushPara(); closeList();
  return out.join("");
}
