#!/usr/bin/env bash
# Installe Meeting Companion (réunions + caméra) depuis ce dépôt cloné, sur Ubuntu/Debian
# ou Arch (et dérivées). Sert aussi à mettre à jour : git pull, puis relancer ce script.
#
# Usage : scripts/install.sh [--ollama] [--no-camera]
#   --ollama      installe aussi Ollama et son modèle (IA locale hors-ligne, ~2 Go)
#   --no-camera   sans la caméra virtuelle (v4l2loopback) ni les outils de capture d'écran
#
# Ce que le script fait (rien d'autre) :
#   1. paquets système : ffmpeg, outils PulseAudio (parec/pactl), de quoi compiler l'appli
#      (WebKitGTK, cmake, clang) ; caméra : v4l2loopback (module noyau), v4l-utils, outil de
#      capture selon le bureau (GNOME/KDE sous Wayland : gpu-screen-recorder, AUR ou Flathub) ;
#   2. Rust (rustup, dans ~/.cargo) s'il manque ou s'il est trop ancien ;
#   3. compile l'appli (rust/) et installe meeting-companion et mc-whisper dans ~/.local/bin ;
#      avec une carte graphique dédiée (NVIDIA, AMD), aussi mc-whisper-gpu (Whisper sur la
#      carte, par Vulkan : en-têtes Vulkan et glslc en plus) ;
#   4. l'icône du menu, puis la vérification (meeting-companion diagnostic).
# Les modèles de transcription (~830 Mo) se téléchargent à la première ouverture de l'appli.
#
# Dans un terminal, le détail des commandes va dans un journal
# (~/.cache/meeting-companion/install-*.log), montré si quelque chose échoue.
set -euo pipefail

WITH_OLLAMA=0
CAMERA=1
for arg in "$@"; do
    case "$arg" in
        --ollama) WITH_OLLAMA=1 ;;
        --no-camera) CAMERA=0 ;;
        -h|--help) sed -n '2,21p' "$0"; exit 0 ;;
        *) echo "Option inconnue : $arg (voir --help)" >&2; exit 1 ;;
    esac
done

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UI_LOG_NAME=install
# shellcheck source=lib/ui.sh
. "$HERE/scripts/lib/ui.sh"
. /etc/os-release
FAMILY="${ID} ${ID_LIKE:-}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$HERE/rust/Cargo.toml" | head -1)"
RUST_MIN="$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$HERE/rust/Cargo.toml" | head -1)"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN="$HOME/.local/bin"
# Carte graphique dédiée (NVIDIA 10de, AMD 1002 ; classe PCI 03 : affichage) : Whisper peut
# s'en servir. Les puces intégrées au processeur (Intel) sont plus lentes que lui : ignorées.
GPU=0
for dev in /sys/bus/pci/devices/*; do
    [[ $(cat "$dev/class" 2>/dev/null) == 0x03* ]] || continue
    case $(cat "$dev/vendor" 2>/dev/null) in 0x10de|0x1002) GPU=1 ;; esac
done
export PATH="$HOME/.cargo/bin:$BIN:$PATH"

# Valeur d'un réglage de ~/.config/meeting-companion/config.toml (section, clé) ; vide si absent.
toml_get() {
    awk -v want="$1" -v key="$2" '
        /^[ \t]*\[/ { sec = $0; gsub(/[][ \t]/, "", sec); next }
        sec == want && $0 ~ "^[ \t]*" key "[ \t]*=" {
            v = $0; sub(/^[^=]*=[ \t]*/, "", v)
            if (v ~ /^"/) { sub(/^"/, "", v); sub(/".*$/, "", v) } else { sub(/[ \t]*(#.*)?$/, "", v) }
            print v; exit
        }
    ' "$CONFIG/meeting-companion/config.toml" 2>/dev/null || true
}

ui_banner "Installation · réunions et caméra · version $VERSION"
ui_steps 7

# --- 1. ta machine ----------------------------------------------------------------------
ui_step "Ta machine"

# Outil de capture d'écran pour la caméra, selon la session graphique :
# X11 : ffmpeg (+ slop, xdpyinfo) ; Wayland wlroots (Sway, Hyprland…) : wf-recorder + slurp ;
# Wayland GNOME/KDE : gpu-screen-recorder par le portail (pas dans les dépôts, étape 5).
CAPTURE=none
if (( CAMERA )); then
    case "${XDG_SESSION_TYPE:-}" in
        x11) CAPTURE=x11 ;;
        wayland)
            case "${XDG_CURRENT_DESKTOP:-}" in
                *GNOME*|*KDE*|*Unity*|*Pantheon*|*Budgie*|*COSMIC*) CAPTURE=portal ;;
                *) CAPTURE=wlroots ;;
            esac ;;
    esac
fi

if [[ $FAMILY != *arch* && $FAMILY != *debian* && $FAMILY != *ubuntu* ]]; then
    ui_err "Distribution non reconnue (${PRETTY_NAME:-$ID})."
    ui_note "Installe à la main ffmpeg, pactl/parec, Rust (rustup), les bibliothèques de WebKitGTK 4.1, \
cmake et clang, puis compile : cd rust && cargo build --release (voir rust/README.md)."
    exit 1
fi
ui_kv "Système" "${PRETTY_NAME:-$ID} · noyau $(uname -r)"
ui_kv "Bureau" "${XDG_CURRENT_DESKTOP:-?} · ${XDG_SESSION_TYPE:-session inconnue}"
case $CAPTURE in
    portal) ui_kv "Caméra" "oui · capture d'écran par gpu-screen-recorder" ;;
    wlroots) ui_kv "Caméra" "oui · capture d'écran par wf-recorder" ;;
    x11) ui_kv "Caméra" "oui · capture d'écran par ffmpeg (X11)" ;;
    none) ui_kv "Caméra" "$( ((CAMERA)) && echo "oui · webcam seulement (session graphique inconnue)" || echo "non (--no-camera)")" ;;
esac
((WITH_OLLAMA)) && ui_kv "IA locale" "Ollama (--ollama)"

# --- 2. paquets système -------------------------------------------------------------------
ui_step "Paquets système"
ui_sudo "Les paquets s'installent avec les droits administrateur."

if [[ $FAMILY == *arch* ]]; then
    # Son, vidéo ; fenêtre (WebKitGTK) ; compilation (whisper.cpp : cmake, clang pour ses
    # liaisons avec Rust).
    # gst-libav : décodeur H.264 de la fenêtre, pour l'aperçu des boucles (sinon écran noir).
    # poppler : pdftotext, pour les PDF donnés à l'IA (onglet Documents).
    PKGS=(ffmpeg libpulse webkit2gtk-4.1 gst-libav gst-plugins-good poppler base-devel cmake clang curl git)
    (( WITH_OLLAMA )) && PKGS+=(ollama)
    # Whisper sur la carte graphique : compilation Vulkan (le pilote de la carte, lui, est
    # celui déjà installé).
    (( GPU )) && PKGS+=(vulkan-headers vulkan-icd-loader shaderc)
    if (( CAMERA )); then
        # En-têtes du noyau en cours (linux, linux-lts, linux-zen…) pour compiler v4l2loopback.
        KERNEL_PKG="$(pacman -Qqo "/usr/lib/modules/$(uname -r)/vmlinuz" 2>/dev/null || echo linux)"
        PKGS+=(v4l2loopback-dkms v4l-utils "${KERNEL_PKG}-headers")
        case $CAPTURE in
            x11) PKGS+=(slop xorg-xdpyinfo) ;;
            wlroots) PKGS+=(wf-recorder slurp) ;;
        esac
    fi
    ui_note "${PKGS[*]}"
    # Pas de « -Sy » seul (mise à jour partielle, déconseillée sur Arch) : si un paquet est
    # introuvable, c'est que la liste locale est périmée et le système à mettre à jour.
    if ! ui_run "Son, vidéo, fenêtre, compilation, caméra" sudo pacman -S --needed --noconfirm "${PKGS[@]}"; then
        ui_err "Paquets introuvables ou refusés."
        ui_note "Mets d'abord le système à jour (sudo pacman -Syu), puis relance."
        exit 1
    fi
else
    PKGS=(ffmpeg pulseaudio-utils curl git build-essential pkg-config cmake clang libclang-dev
          libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev librsvg2-dev
          gstreamer1.0-libav gstreamer1.0-plugins-good poppler-utils)
    (( GPU )) && PKGS+=(libvulkan-dev glslc)
    ui_run "Liste des paquets" sudo apt-get update -q || true
    ui_note "${PKGS[*]}"
    if ! ui_run "Son, vidéo, fenêtre, compilation" sudo apt-get install -y "${PKGS[@]}"; then
        ui_err "Installation des paquets impossible."
        ui_note "La fenêtre demande WebKitGTK 4.1 : Ubuntu 22.04 ou plus récent, Debian 12 ou plus récent."
        exit 1
    fi
    if (( CAMERA )); then
        CAM_PKGS=(v4l2loopback-dkms v4l-utils "linux-headers-$(uname -r)")
        case $CAPTURE in
            x11) CAM_PKGS+=(slop x11-utils) ;;
            wlroots) CAM_PKGS+=(wf-recorder slurp) ;;
        esac
        # À part : un module noyau qui ne compile pas ne doit pas empêcher les réunions.
        ui_run "Caméra virtuelle (v4l2loopback)" sudo apt-get install -y "${CAM_PKGS[@]}" \
            || ui_warn "Caméra : paquets non installés (les réunions marchent quand même, voir docs/CAMERA.md)."
    fi
    if (( WITH_OLLAMA )) && ! command -v ollama >/dev/null; then
        ui_run "Ollama (script officiel)" bash -c 'curl -fsSL https://ollama.com/install.sh | sh' \
            || ui_warn "Ollama non installé : l'IA en ligne reste disponible."
    fi
fi

# --- 3. Rust ------------------------------------------------------------------------------
ui_step "Rust"
rust_ok() {
    local v
    v="$(rustc --version 2>/dev/null | awk '{print $2}')"
    v="${v%%-*}"
    [[ -n $v && "$(printf '%s\n%s\n' "$RUST_MIN" "$v" | sort -V | head -1)" == "$RUST_MIN" ]]
}
if rust_ok; then
    ui_ok "$(rustc --version | awk '{print "Rust", $2}') déjà là"
elif command -v rustup >/dev/null; then
    # Rust de la distribution trop ancien, ou rustup déjà là : la version stable pour cette
    # compilation seulement (la version par défaut de ta machine ne change pas).
    ui_run "Rust stable (rustup)" rustup toolchain install stable --profile minimal || {
        ui_err "Rust n'a pas pu être installé (connexion ?)."
        exit 1; }
    export RUSTUP_TOOLCHAIN=stable
else
    # Dans ~/.cargo, sans toucher aux fichiers du shell : seul ce script s'en sert.
    ui_run "Rust (rustup, dans ~/.cargo)" bash -c \
        "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path" || {
        ui_err "Rust n'a pas pu être installé (connexion ?)."
        exit 1; }
fi
if ! rust_ok; then
    ui_err "Rust $RUST_MIN ou plus récent est nécessaire (trouvé : $(rustc --version 2>/dev/null || echo aucun))."
    exit 1
fi

# --- 4. l'application ---------------------------------------------------------------------
ui_step "Application"
# Seul ce qui a changé depuis la dernière fois est recompilé (dossier rust/target).
if ! ui_run "Compilation de Meeting Companion $VERSION (plusieurs minutes la première fois)" \
        cargo build --release --locked --manifest-path "$HERE/rust/Cargo.toml"; then
    ui_err "Compilation impossible. L'appli déjà installée (s'il y en a une) reste en place."
    exit 1
fi

# Copie puis renommage : remplace aussi un programme en cours d'exécution (la fenêtre
# ouverte, la diffusion de la caméra continuent avec l'ancien jusqu'à leur arrêt).
mkdir -p "$BIN"
for exe in meeting-companion mc-whisper; do
    install -m 755 "$HERE/rust/target/release/$exe" "$BIN/.$exe.new"
    mv -f "$BIN/.$exe.new" "$BIN/$exe"
done
ui_ok "meeting-companion et mc-whisper installés dans ~/.local/bin"

# Whisper sur la carte graphique : un second programme, compilé à part (dossier target/gpu).
# En cas d'échec, l'appli garde le processeur : rien d'autre ne change.
if (( GPU )); then
    if ui_run "Whisper sur la carte graphique (Vulkan, quelques minutes la première fois)" \
            env CARGO_TARGET_DIR="$HERE/rust/target/gpu" cargo build --release --locked \
            --manifest-path "$HERE/rust/Cargo.toml" -p mc-whisper --features vulkan; then
        install -m 755 "$HERE/rust/target/gpu/release/mc-whisper" "$BIN/.mc-whisper-gpu.new"
        mv -f "$BIN/.mc-whisper-gpu.new" "$BIN/mc-whisper-gpu"
        ui_ok "mc-whisper-gpu installé : la retranscription peut utiliser la carte graphique"
    else
        ui_warn "Version carte graphique non compilée : Whisper reste sur le processeur."
    fi
fi

if (( WITH_OLLAMA )) && command -v ollama >/dev/null; then
    OLLAMA_MODEL="$(toml_get llm ollama_model)"
    OLLAMA_MODEL="${OLLAMA_MODEL:-qwen2.5:3b}"
    pull_ollama() {
        local served=""
        if ! ollama list >/dev/null 2>&1; then
            ollama serve >/dev/null 2>&1 &
            served=$!
            for _ in $(seq 20); do ollama list >/dev/null 2>&1 && break; sleep 0.5; done
        fi
        ollama pull "$1"
        local rc=$?
        [[ -n $served ]] && kill "$served" 2>/dev/null
        return $rc
    }
    ui_run "Modèle d'IA locale $OLLAMA_MODEL (~2 Go la première fois)" pull_ollama "$OLLAMA_MODEL" \
        || ui_warn "Modèle d'IA locale non téléchargé : ollama pull $OLLAMA_MODEL"
fi

# --- 5. capture d'écran ---------------------------------------------------------------------
ui_step "Capture d'écran"
# gpu-screen-recorder : seul moyen de filmer l'écran sous GNOME/KDE en Wayland (portail).
# Absent des dépôts officiels : AUR sur Arch (yay/paru s'il y en a un, sinon makepkg),
# Flathub ailleurs (avec une petite commande gpu-screen-recorder qui lance le flatpak).
install_gsr_aur() {
    if command -v yay >/dev/null; then
        yay -S --needed --noconfirm gpu-screen-recorder
    elif command -v paru >/dev/null; then
        paru -S --needed --noconfirm gpu-screen-recorder
    else
        sudo pacman -S --needed --noconfirm git base-devel
        local tmp
        tmp="$(mktemp -d)"
        git clone -q --depth 1 https://aur.archlinux.org/gpu-screen-recorder.git "$tmp/gsr" &&
            (cd "$tmp/gsr" && makepkg -si --noconfirm --needed)
        local rc=$?
        rm -rf "$tmp"
        return $rc
    fi
}
install_gsr_flatpak() {
    if ! command -v flatpak >/dev/null; then
        sudo apt-get install -y flatpak || return 1
    fi
    flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo &&
        flatpak install --user -y --noninteractive flathub com.dec05eba.gpu_screen_recorder || return 1
    mkdir -p "$BIN"
    cat > "$BIN/gpu-screen-recorder" <<'EOF'
#!/bin/sh
# Installé par Meeting Companion (scripts/install.sh) : l'outil en ligne de commande du flatpak.
exec flatpak run --command=gpu-screen-recorder com.dec05eba.gpu_screen_recorder "$@"
EOF
    chmod +x "$BIN/gpu-screen-recorder"
}
case $CAPTURE in
    portal)
        if command -v gpu-screen-recorder >/dev/null; then
            ui_ok "gpu-screen-recorder déjà là"
        elif [[ $FAMILY == *arch* ]]; then
            ui_run "gpu-screen-recorder (AUR, compilation)" install_gsr_aur \
                || ui_warn "gpu-screen-recorder non installé : la boucle depuis la webcam marche quand même (voir docs/CAMERA.md)."
        else
            ui_run "gpu-screen-recorder (Flathub)" install_gsr_flatpak \
                || ui_warn "gpu-screen-recorder non installé : la boucle depuis la webcam marche quand même (voir docs/CAMERA.md)."
        fi ;;
    x11|wlroots) ui_ok "Outils installés à l'étape 2" ;;
    none) ui_ok "$( ((CAMERA)) && echo "Rien à faire (webcam seulement)" || echo "Sautée (--no-camera)")" ;;
esac

# --- 6. menu des applications ---------------------------------------------------------------
ui_step "Menu des applications"
APPS="$DATA/applications"
ICONS="$DATA/icons/hicolor/scalable/apps"
mkdir -p "$APPS" "$ICONS"
cp "$HERE/rust/app/ui/logo.svg" "$ICONS/meeting-companion.svg"
# Ligne Exec (norme freedesktop) : chemin entre guillemets, " ` $ \ échappés, % doublé, puis
# les \ encore doublés (règle des chaînes).
exe="$BIN/meeting-companion"
exe="${exe//\\/\\\\}"; exe="${exe//\"/\\\"}"; exe="${exe//\`/\\\`}"; exe="${exe//\$/\\\$}"; exe="${exe//%/%%}"
exe="\"$exe\""
exe="${exe//\\/\\\\}"
# StartupWMClass : nom de la fenêtre (le programme meeting-companion), pour que le bureau la
# relie à cette entrée (icône et nom dans la barre des tâches). StartupNotify : le bureau donne un
# jeton d'activation, qui permet de remettre devant la fenêtre déjà ouverte quand on clique
# de nouveau sur l'icône (rust/app/src/raise.rs).
cat > "$APPS/meeting-companion.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Meeting Companion
GenericName=Réunions et caméra
Comment=Transcription de réunion, questions à l'IA, synthèse ; boucle vidéo en webcam
Exec=$exe
Icon=meeting-companion
Terminal=false
Categories=Office;AudioVideo;
Keywords=réunion;transcription;whisper;parakeet;compte rendu;meeting;webcam;caméra;boucle;
StartupNotify=true
StartupWMClass=meeting-companion
EOF
update-desktop-database "$APPS" >/dev/null 2>&1 || true
gtk-update-icon-cache -q -t "$DATA/icons/hicolor" >/dev/null 2>&1 || true
ui_ok "Meeting Companion dans le menu des applications"

# ~/.local/bin absent du PATH des prochains terminaux : ajouté au fichier du shell.
# Vérifié dans un environnement neuf (env -i) : celui de ce script a déjà ~/.local/bin.
# Shell de l'utilisateur (zsh compris), en mode interactif : le ~/.bashrc d'Arch s'arrête
# dès la première ligne hors interactif, et c'est un terminal interactif qu'on ouvrira.
ME="${USER:-$(id -un)}"
LOGIN_SHELL="${SHELL:-/bin/bash}"
NEW_TERMINAL=0
if ! env -i HOME="$HOME" USER="$ME" TERM=dumb "$LOGIN_SHELL" -lic 'command -v meeting-companion' </dev/null >/dev/null 2>&1; then
    MARK="# Ajouté par Meeting Companion (scripts/install.sh) : la commande meeting-companion."
    case "$(basename "$LOGIN_SHELL")" in
        fish) fish -c 'fish_add_path -U ~/.local/bin' >/dev/null 2>&1 || true ;;
        zsh|bash)
            RC="$HOME/.$(basename "$LOGIN_SHELL")rc"
            grep -qsF "$MARK" "$RC" || printf '\n%s\nexport PATH="$HOME/.local/bin:$PATH"\n' "$MARK" >>"$RC" ;;
        *)
            grep -qsF "$MARK" "$HOME/.profile" || printf '\n%s\nexport PATH="$HOME/.local/bin:$PATH"\n' "$MARK" >>"$HOME/.profile" ;;
    esac
    NEW_TERMINAL=1
    ui_ok "Commande meeting-companion ajoutée au PATH de ton shell"
fi

# --- 7. vérification ----------------------------------------------------------------------
ui_step "Vérification"
# Les vérifications de meeting-companion diagnostic, sans le rapport qu'il écrit pour qui
# t'aide : on l'enlève (rien n'a été demandé à envoyer).
stamp="$(mktemp)"
"$BIN/meeting-companion" diagnostic 2>&1 | sed '/^Rapport à envoyer/,$d' | tee -a "$UI_LOG" | sed 's/^/  /' || true
find "$HOME" -maxdepth 1 -name 'meeting-companion-diagnostic-*.txt' -newer "$stamp" -delete 2>/dev/null || true
rm -f "$stamp"

# --- récapitulatif ------------------------------------------------------------------------
lines=("${GREEN}${B}Installé en $(ui_duration $((SECONDS - UI_START)))${R}"
       ""
       "${B}Lancer${R}        menu des applications → ${B}Meeting Companion${R}"
       "              ou dans un terminal : ${BLUE}meeting-companion${R}"
       "${B}1re ouverture${R} les modèles de transcription se téléchargent"
       "              (~830 Mo, une seule fois)"
       "${B}IA gratuite${R}   une clé sur ${BLUE}aistudio.google.com/apikey${R}"
       "              à coller dans Réglages, dans l'appli"
       "${B}Mettre à jour${R} ${BLUE}git pull${R} puis ${BLUE}scripts/install.sh${R}")
((NEW_TERMINAL)) && lines+=("" "${YELLOW}Ouvre un nouveau terminal${R} pour que ${BLUE}meeting-companion${R} soit trouvée")
((UI_FANCY)) && lines+=("" "${GREY}Journal : ${UI_LOG/#$HOME/\~}${R}")
ui_box "Meeting Companion est prêt" "${lines[@]}"
if ((${#UI_WARNINGS[@]})); then
    printf '  %sÀ regarder :%s\n' "$B" "$R"
    for w in "${UI_WARNINGS[@]}"; do printf '  %s!%s %s\n' "$YELLOW" "$R" "$w"; done
    printf '\n'
fi
