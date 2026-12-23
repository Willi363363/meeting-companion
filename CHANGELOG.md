# Nouveautés

Une section par version (`version` dans `rust/Cargo.toml`), écrite pour ceux qui se servent
de l'appli.

## Prochaine version

- **Nouvelle interface** : barre latérale, commandes en pastilles, réglages en listes
  groupées, police Inter embarquée, thème clair ou sombre.
- **Réunions passées dans la barre latérale**, groupées par date et filtrées dès que tu
  tapes ; Entrée cherche dans toutes les transcriptions. Une réunion se relit comme une
  note : Synthèse, Transcription, Questions.
- **Pendant la séance**, chaque question à l'IA est épinglée dans la transcription, à son
  heure ; un clic montre la réponse.
- **Texte agrandissable** jusqu'à 300 % (`Ctrl +`, `Ctrl −`, ou Réglages › Général).
- **Documents** : importe un PDF ou un texte, l'IA le lit et répond à tes demandes. Les
  documents cochés servent aussi pendant les réunions.
- **Whisper sur la carte graphique** (NVIDIA ou AMD) : retranscription d'après l'appel bien
  plus rapide, et relecture de chaque phrase en direct. En automatique, seulement sur
  secteur.
- **Caméra** : une boucle se prépare aussi pendant une réunion, en priorité basse. Nouvelle
  section « Mes enregistrements », pour refaire une boucle sans refilmer.
- **IA locale** : Ollama est entièrement arrêté après chaque synthèse, sa mémoire est
  libérée.
- Nouveaux raccourcis : `Alt+S` (barre latérale), `Alt+H` (recherche).

## 2.0.0-alpha.1 (2026-11-12) : Linux

- Appli de bureau en Rust (Tauri 2) : transcription en direct, questions à l'IA, synthèse,
  caméra virtuelle avec boucle d'absence.
- Installation et mise à jour depuis le dépôt cloné, avec `scripts/install.sh`.
- Commandes du terminal : `away`, `back`, `stop` et `diagnostic`.
- Les modèles de transcription se téléchargent à la première ouverture.
- Windows : pas encore.
