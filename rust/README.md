# Code de Meeting Companion

L'appli, écrite en Rust avec [Tauri 2](https://tauri.app). Pour l'installer et s'en servir :
[README principal](../README.md). Pourquoi Rust et Tauri :
[ADR 0002](../docs/adr/0002-rust-tauri.md).

Sous Linux, tout est en place. Sous Windows, le code compile et ses tests tournent, mais la
capture du son et la caméra restent à écrire. Il n'y a ni installeur ni mise à jour
automatique : on passe par `git pull`, puis `scripts/install.sh`.

## Compiler et lancer

Sous Ubuntu, Debian et Arch, `scripts/install.sh` fait tout ce qui suit. À la main, il faut :

- Rust 1.90 ou plus récent (`rustup`), cmake et clang (pour whisper.cpp) ;
- WebKitGTK : `webkit2gtk-4.1` sur Arch ; `libwebkit2gtk-4.1-dev libgtk-3-dev
  libsoup-3.0-dev` sur Ubuntu et Debian ;
- à l'usage : ffmpeg et `parec` (`libpulse` sur Arch, `pulseaudio-utils` sur Ubuntu et
  Debian), et pour la caméra le module v4l2loopback
  ([détails](../docs/CAMERA.md#installation-détaillée)).

```sh
cd rust
cargo build --release && ./target/release/meeting-companion   # l'appli, et mc-whisper à côté
cargo fmt --check && cargo clippy --all-targets && cargo test
```

Pour installer à la main, copie `target/release/meeting-companion` et
`target/release/mc-whisper` dans un même dossier du `PATH` : l'appli cherche `mc-whisper` à
côté d'elle.

La page (`app/ui/`) est embarquée à la compilation : recompile après l'avoir modifiée.

### Whisper sur la carte graphique

C'est une seconde version de `mc-whisper`, compilée avec Vulkan et installée sous le nom
`mc-whisper-gpu`. Paquets : `vulkan-headers shaderc` sur Arch, `libvulkan-dev glslc` sur
Ubuntu et Debian.

```sh
CARGO_TARGET_DIR=target/gpu cargo build --release -p mc-whisper --features vulkan
cp target/gpu/release/mc-whisper ~/.local/bin/mc-whisper-gpu
target/gpu/release/mc-whisper --list-gpus      # les cartes vues par Vulkan
```

## Organisation

```
rust/
├── crates/mc-core/   le travail, sans interface : réglages, réunions, recherche, IA,
│                     synthèse, partage, son, transcription, séance en direct, caméra
├── app/              l'appli Tauri (programme « meeting-companion ») : fenêtre, app://, hub
│   └── ui/           la page de la fenêtre (HTML, JS, CSS)
└── whisper-worker/   « mc-whisper » : Whisper (whisper.cpp) dans un processus à part
```

Détail des modules : [Réunions](../docs/REUNIONS.md#architecture),
[Caméra](../docs/CAMERA.md#architecture).

**Page et programme.** `app/src/hub.rs` reçoit les commandes de la page (`{cmd: …}`), les
traite dans l'ordre et renvoie des événements (`{type: …}`).

**Pourquoi Whisper à part.** whisper.cpp et onnxruntime (Parakeet, Silero, voix) embarquent
chacun leur copie de `std::regex`. Dans un même programme, l'un appelle le code de l'autre,
et tout plante au chargement de Parakeet. À part, on peut aussi arrêter Whisper net.
`MC_WHISPER_BIN` et `MC_WHISPER_GPU_BIN` indiquent un autre emplacement.

**Mélangeur de la caméra.** C'est l'appli relancée sans fenêtre
(`meeting-companion camera.mixer …`). Il continue si la fenêtre se ferme ou se recharge. On
lui parle par `mixer.json` et le signal SIGUSR1 ; son état est dans `play.json`.

## Tests

`cargo test` ne demande ni clé, ni modèle, ni carte graphique. Les clients d'IA (LiteLLM,
Claude, Ollama) y parlent à de faux serveurs locaux (`crates/mc-core/tests/llm_http.rs`).

Les tests marqués `ignored` se lancent à la main. **Séance complète**, sur une sortie son
virtuelle, sans écouter ton micro :

```sh
pactl load-module module-null-sink sink_name=mc_test
MC_TEST_WAV=phrase.wav cargo test -p mc-core --test real_session -- --ignored --nocapture
pactl unload-module module-null-sink
```

**Retranscription**, sur la carte puis sur le processeur (copie d'abord `mc-whisper-gpu` dans
`target/release/`) :

```sh
MC_AUDIO=extrait.ogg cargo test -p mc-core --release --test real_gpu -- --ignored --nocapture
```

## Mesurer le lancement et la mémoire

`MC_BENCH=1` affiche le temps jusqu'à la page utilisable, puis la mémoire (PSS) de l'appli et
de ses processus WebKit. `T0` est l'heure du lancement :

```sh
T0=$(date +%s.%N) MC_BENCH=1 ./target/release/meeting-companion
```

Mesuré pendant le développement (i7-13650HX, puces Intel et NVIDIA, Arch, Wayland), deux
séries le même jour : page utilisable en 0,44 et 0,45 s une fois le programme en cache
(2,42 s à froid), mémoire au repos ≈ 365 et ≈ 241 Mo. L'état de la machine (pilotes, version
de WebKitGTK) change ces chiffres d'une série à l'autre.

Deux réglages de WebKitGTK (`app/src/graphics.rs`) évitent de charger les pilotes de la carte
NVIDIA à côté de ceux de la puce Intel, et le rendu par DMA-BUF. Sans eux, la mémoire au
repos montait à ≈ 495 Mo.
