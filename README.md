<p align="center"><img src="rust/app/ui/logo.svg" width="96" alt=""></p>

# Meeting Companion

Une appli de bureau pour Linux qui accompagne tes réunions en visio (Teams, Zoom, Meet…).
Elle ne remplace pas l'appli de visio : elle tourne à côté.

| Espace | Ce qu'il fait |
|---|---|
| **Réunion** | transcrit l'appel **en direct** (ton micro et le son des autres), répond à tes **questions par l'IA** pendant l'appel, écrit une **synthèse** à la fin. Réunions passées, recherche, rapport de la semaine, import d'un enregistrement |
| **Documents** | donne des PDF ou des textes à l'IA, pour l'interroger dessus |
| **Caméra** | crée une **boucle vidéo** de toi et la montre à la place de ta webcam quand tu t'absentes, par une **caméra virtuelle** |

La transcription se fait sur ta machine, sans carte graphique obligatoire. L'IA est au
choix : une clé gratuite (Gemini, OpenRouter, Groq), Ollama en local, un proxy LiteLLM ou
Claude (payant). Avec une IA en ligne, le texte de la réunion part chez ce service.

L'appli est écrite en Rust avec Tauri 2 ([pourquoi](docs/adr/0002-rust-tauri.md)).

> **Consentement.** Préviens **tous les participants** avant de transcrire une réunion, et
> obtiens leur accord si le contexte l'exige. En France, enregistrer une conversation à
> l'insu des personnes est une atteinte à la vie privée.
>
> **Caméra.** Dis aussi aux participants quand une boucle est montrée à la place de ta
> caméra en direct.

## Installation

Ubuntu 22.04 ou plus récent, Debian 12 ou plus récent, Arch et dérivées :

```bash
git clone https://github.com/Willi363363/meeting-companion.git
cd meeting-companion
scripts/install.sh            # --ollama : IA locale hors-ligne · --no-camera : sans la caméra
```

Le script :

1. installe les paquets système (son, ffmpeg, WebKitGTK, outils de compilation, caméra
   virtuelle v4l2loopback, outil de capture d'écran adapté à ton bureau) ;
2. installe Rust s'il manque ou s'il est trop ancien ;
3. compile l'appli (plusieurs minutes la première fois ; `rust/target` prend quelques Go) ;
4. installe la commande `meeting-companion` dans `~/.local/bin` et l'icône
   **Meeting Companion** dans le menu des applications ;
5. vérifie l'installation et dit ce qui manque encore.

À la première ouverture, l'appli télécharge les modèles de transcription (Parakeet
≈ 640 Mo, Whisper small ≈ 190 Mo, Silero ≈ 2 Mo), une seule fois. Pour l'IA, le plus simple
est [une clé Gemini gratuite](docs/REUNIONS.md#une-clé-gemini-gratuite).

**Mettre à jour** : `git pull`, puis `scripts/install.sh`. Réglages et réunions ne bougent
pas.

**Désinstaller** : `scripts/uninstall.sh` retire l'appli et garde tes réglages et données.
`--purge` retire aussi réglages, clés, modèles, documents importés et fichiers de
compilation ; `--packages` retire les paquets système propres à l'appli. Tes réunions et tes
boucles vidéo ne sont jamais effacées.

Autre distribution : [installation à la main](rust/README.md#compiler-et-lancer). Bureau
GNOME ou KDE, Secure Boot : [Caméra](docs/CAMERA.md#installation-détaillée).

**Windows** : pas encore. Le programme compile et ses tests tournent sous Windows, mais la
capture du son et la caméra n'y sont pas écrites.

## Utilisation

Ouvre **Meeting Companion** depuis le menu des applications. La barre latérale propose
**Nouvelle réunion** et **Rapport de la semaine**, liste tes réunions passées par date, et
mène à **Documents**, **Caméra** et **Réglages**. Fermer la fenêtre quitte l'appli ; elle
demande confirmation si quelque chose est en cours.

**Réunion** : lance ton appel dans l'appli de visio. Meeting Companion le détecte et propose
de le transcrire. « Moi » est ton micro, « Eux » le son de l'appel. Tu poses tes questions à
l'IA à droite de la transcription. À l'arrêt, la synthèse s'écrit toute seule.
→ [Guide des réunions](docs/REUNIONS.md)

**Documents** : importe un PDF, un `.txt` ou un `.md` (ou glisse-le sur la page). L'appli
en garde une version texte (`pdftotext` pour les PDF) et la donne à l'IA : pose une question
dessus, demande un résumé ou un exercice, puis continue la conversation. Les documents
cochés servent aussi aux questions posées pendant une réunion. Un PDF scanné (des images,
sans texte) est refusé.

**Caméra** : filme ta vignette de visio ou ta webcam, l'appli en fait une boucle. Active
ensuite **Ma caméra** et choisis « Integrated Camera » dans l'appli de visio. Elle montre ta
webcam en direct ; **« Je m'absente »** (`Alt+A`) passe sur la boucle, **« Je suis de
retour »** revient au direct.
→ [Guide de la caméra](docs/CAMERA.md)

### Dans le terminal

```bash
meeting-companion                 # ouvre la fenêtre
meeting-companion away            # je m'absente : la caméra virtuelle passe sur ta boucle
meeting-companion back            # je suis de retour : elle repasse sur ta webcam
meeting-companion stop            # arrête la diffusion (le voyant de la webcam s'éteint)
meeting-companion diagnostic      # vérifie l'installation et écrit un rapport
meeting-companion --version
```

`away`, `back` et `stop` marchent fenêtre fermée : associe-les à des raccourcis clavier dans
les réglages de ton bureau. Tout le reste se fait dans la fenêtre.

## Configuration

Les choix faits dans **Réglages** sont retenus par la fenêtre et passent devant le reste.
Les valeurs de départ et les réglages avancés s'écrivent à la main dans
`~/.config/meeting-companion/config.toml` (modèle commenté :
[`config.example.toml`](config.example.toml)).

Chaque réglage existe aussi en variable d'environnement, qui passe devant le fichier :
`MEETING_COMPANION_STT_MODEL=small`, `MEETING_COMPANION_CAMERA_HEIGHT=1080`.
`MEETING_COMPANION_CONFIG` indique un autre fichier.

## Tes données

| Quoi | Où |
|---|---|
| Réunions : transcription, synthèse, audio | `~/Reunions` (réglage `meetings_dir`) |
| `config.toml`, clés d'IA, partage | `~/.config/meeting-companion/` |
| Choix faits dans Réglages | `~/.local/share/io.github.willi363363.meeting-companion/` |
| Modèles, profils, voix retenues, journaux | `~/.local/share/meeting-companion/` |
| Documents (version texte) | `~/.local/share/meeting-companion/documents/` |
| Enregistrements et boucles vidéo | `~/.local/share/meeting-companion/camera/` |

L'appli ne fait pas de sauvegarde : inclus ces dossiers dans celle de ton ordinateur. Les
transcriptions contiennent les paroles d'autres personnes : un dossier synchronisé avec un
service en ligne les y envoie.

## Organisation du code

```
rust/
├── crates/mc-core/   le travail, sans interface : réglages, son, transcription, IA,
│                     synthèse, réunions passées, documents, import, caméra
├── app/              l'appli Tauri 2 (programme « meeting-companion ») : fenêtre, terminal
│   └── ui/           la page de la fenêtre (HTML, JS, CSS), embarquée à la compilation
└── whisper-worker/   « mc-whisper » : Whisper (whisper.cpp) dans un processus à part
scripts/              installation, désinstallation, test d'installation
docs/                 guides et décisions d'architecture
```

La page parle au programme par l'IPC de Tauri : pas de serveur local ni de port ouvert.
Détails : [rust/README.md](rust/README.md),
[Réunions](docs/REUNIONS.md#architecture), [Caméra](docs/CAMERA.md#architecture).

## Dépannage

`meeting-companion diagnostic`, ou Réglages → Aide et diagnostic → « Créer un diagnostic »,
dit ce qui manque et écrit un fichier dans ton dossier personnel, à envoyer à qui t'aide. Il
ne contient ni transcription, ni synthèse, ni clé, ni vidéo. Problèmes connus :
[Réunions](docs/REUNIONS.md#dépannage), [Caméra](docs/CAMERA.md#installation-détaillée).

## Développement

```bash
cd rust
cargo build --release && ./target/release/meeting-companion
cargo fmt --check && cargo clippy --all-targets && cargo test
```

GitHub vérifie la mise en forme, Clippy et les tests sous Linux et Windows quand `rust/`
change (`.github/workflows/rust.yml`). Il refait aussi l'installation complète sur Ubuntu et
Arch vierges quand l'installation change, chaque lundi ou à la demande
(`.github/workflows/install.yml`). Le même test en local :

```bash
docker run --rm -v "$PWD":/src:ro ubuntu:24.04 bash /src/scripts/ci/test-install.sh
```

Nouvelle version : change `version` dans `rust/Cargo.toml` et ajoute sa section dans
[`CHANGELOG.md`](CHANGELOG.md).

## Auteurs

- [Willi363363](https://github.com/Willi363363)
- [Hypotew](https://github.com/Hypotew)
