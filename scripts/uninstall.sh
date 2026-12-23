#!/usr/bin/env bash
# Désinstalle Meeting Companion (ce que scripts/install.sh a mis en place).
#
# Usage : scripts/uninstall.sh [--purge] [--packages] [--yes]
#   (sans option)  retire l'appli : diffusion arrêtée, caméra virtuelle, icône du menu,
#                  commandes meeting-companion, mc-whisper et mc-whisper-gpu. Tes réglages et
#                  données restent : réinstaller plus tard retrouve tout.
#   --purge        retire aussi réglages, clés d'IA, choix faits dans la fenêtre, modèles de
#                  transcription, documents importés, empreintes vocales, journaux, compilation
#                  (rust/target) et gpu-screen-recorder (Flathub) installé pour l'appli.
#   --packages     retire aussi les paquets système propres à l'appli (v4l2loopback,
#                  gpu-screen-recorder). ffmpeg, PulseAudio, WebKitGTK, outils de compilation,
#                  Rust : gardés, d'autres programmes s'en servent.
#   --yes          ne pose pas de question
#
# Jamais supprimés : tes réunions (~/Reunions) et tes boucles vidéo
# (~/.local/share/meeting-companion/camera). Le script affiche où elles sont ; à toi de les
# effacer si tu le veux vraiment.
set -uo pipefail

PURGE=0
PACKAGES=0
UI_YES=0
for arg in "$@"; do
    case "$arg" in
        --purge) PURGE=1 ;;
        --packages) PACKAGES=1 ;;
        --yes|-y) UI_YES=1 ;;
        -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
        *) echo "Option inconnue : $arg (voir --help)" >&2; exit 1 ;;
    esac
done

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UI_LOG_NAME=uninstall
# shellcheck source=lib/ui.sh
. "$HERE/scripts/lib/ui.sh"

CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}"
BIN="$HOME/.local/bin"
GSR_WRAPPER="$BIN/gpu-screen-recorder"
GSR_MARK="Installé par Meeting Companion"          # commande créée par install.sh
WEBVIEW="$DATA/io.github.willi363363.meeting-companion"    # stockage de la fenêtre (Réglages)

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
# Où sont réunions et boucles (d'après les réglages).
MEETINGS="$(toml_get "" meetings_dir)"
MEETINGS="${MEETINGS:-$HOME/Reunions}"
MEETINGS="${MEETINGS/#\~/$HOME}"
LOOPS="$(toml_get camera data_dir)"
LOOPS="${LOOPS:-$DATA/meeting-companion/camera}"
LOOPS="${LOOPS/#\~/$HOME}"
TARGET="$HERE/rust/target"
short() { echo "${1/#$HOME/\~}"; }
# Vrai si ce chemin est, contient ou se trouve dans le dossier des réunions ou des boucles.
kept() {
    local k
    for k in "$MEETINGS" "$LOOPS" "$DATA/meeting-companion/camera"; do
        k="${k%/}"
        [[ $1/ == "$k"/* || $k/ == "$1"/* ]] && return 0
    done
    return 1
}
size() { [[ -d $1 ]] && du -sh "$1" 2>/dev/null | cut -f1 || echo "vide"; }

ui_banner "Désinstallation"

printf '  %sRetiré%s\n' "$B" "$R"
printf '  %s✘%s l'"'"'appli : commandes meeting-companion, mc-whisper et mc-whisper-gpu, icône du menu\n' "$RED" "$R"
printf '  %s✘%s ce qui tourne : fenêtre, diffusion caméra, caméra virtuelle\n' "$RED" "$R"
((PURGE)) && printf '  %s✘%s réglages, clés d'"'"'IA, modèles, documents importés, empreintes vocales, journaux, compilation %s(%s)%s\n' "$RED" "$R" "$GREY" "$(size "$TARGET")" "$R"
((PACKAGES)) && printf '  %s✘%s paquets système : v4l2loopback, gpu-screen-recorder\n' "$RED" "$R"
printf '\n  %sGardé%s\n' "$B" "$R"
printf '  %s✔%s tes réunions     %s %s(%s)%s\n' "$GREEN" "$R" "$(short "$MEETINGS")" "$GREY" "$(size "$MEETINGS")" "$R"
printf '  %s✔%s tes boucles      %s %s(%s)%s\n' "$GREEN" "$R" "$(short "$LOOPS")" "$GREY" "$(size "$LOOPS")" "$R"
((PURGE)) || printf '  %s✔%s tes réglages et clés %s(--purge pour les retirer aussi)%s\n' "$GREEN" "$R" "$GREY" "$R"
printf '\n'
if ! ui_confirm "Désinstaller Meeting Companion ?"; then
    printf '\n  Rien n'"'"'a été fait.\n\n'
    exit 0
fi

ui_steps $((2 + PURGE + PACKAGES))
VCAM_LOADED=0
grep -q '^v4l2loopback ' /proc/modules 2>/dev/null && VCAM_LOADED=1
if ((VCAM_LOADED || PACKAGES)); then
    ui_sudo "Retirer la caméra virtuelle et les paquets demande les droits administrateur." \
        || ui_warn "Sans droits administrateur : caméra virtuelle et paquets laissés en place."
fi

# --- ce qui tourne ------------------------------------------------------------------------
ui_step "Ce qui tourne"
[[ -x $BIN/meeting-companion ]] && "$BIN/meeting-companion" stop >/dev/null 2>&1
ui_ok "Diffusion arrêtée"
# Linux coupe le nom d'un processus à 15 caractères : « meeting-compani ».
if pkill -u "$(id -u)" -x meeting-compani 2>/dev/null; then
    ui_ok "Fenêtre fermée"
else
    ui_ok "Fenêtre déjà fermée"
fi
if ((VCAM_LOADED)); then
    ui_run "Caméra virtuelle retirée" sudo modprobe -r v4l2loopback \
        || ui_warn "Caméra virtuelle encore ouverte par une appli ? Elle disparaîtra au redémarrage."
fi

# --- l'appli ------------------------------------------------------------------------------
ui_step "Application"
rm -f "$DATA/applications/meeting-companion.desktop" "$DATA/icons/hicolor/scalable/apps/meeting-companion.svg"
ui_ok "Icône du menu"
if [[ -e $BIN/meeting-companion || -e $BIN/mc-whisper || -e $BIN/mc-whisper-gpu ]]; then
    rm -f "$BIN/meeting-companion" "$BIN/mc-whisper" "$BIN/mc-whisper-gpu" "$BIN/.mc-whisper-gpu.new"
    ui_ok "Commandes meeting-companion, mc-whisper et mc-whisper-gpu"
else
    ui_ok "Commande meeting-companion déjà retirée"
fi

# --- --purge : réglages, modèles, outils compilés pour l'appli ------------------------------
if ((PURGE)); then
    ui_step "Réglages et données de l'appli"
    rm -rf "$CONFIG/meeting-companion" "$WEBVIEW"
    ui_ok "Réglages, clés d'IA, choix faits dans la fenêtre"
    # Le dossier de données contient aussi les boucles (camera/) : tout sauf ce qu'on garde.
    for entry in "$DATA/meeting-companion"/* "$DATA/meeting-companion"/.[!.]*; do
        [[ -e $entry ]] && ! kept "$entry" && rm -rf "$entry"
    done
    rmdir "$DATA/meeting-companion" 2>/dev/null
    # Anciens journaux d'installation ; celui de cette désinstallation, en cours, reste.
    find "$CACHE/meeting-companion" -type f ! -path "$UI_LOG" -delete 2>/dev/null
    ui_ok "Modèles de transcription, documents importés, empreintes vocales, journaux"
    if [[ -d $TARGET ]]; then
        rm -rf "$TARGET"
        ui_ok "Fichiers de compilation (rust/target)"
    fi
    if [[ -f $GSR_WRAPPER ]] && grep -qE "$GSR_MARK" "$GSR_WRAPPER"; then
        rm -f "$GSR_WRAPPER"
        if command -v flatpak >/dev/null; then
            ui_run "gpu-screen-recorder (Flathub)" \
                flatpak uninstall --user -y --noninteractive com.dec05eba.gpu_screen_recorder || true
        fi
    fi
fi

# --- --packages : paquets système propres à l'appli -------------------------------------------
if ((PACKAGES)); then
    ui_step "Paquets système"
    . /etc/os-release
    FAMILY="${ID} ${ID_LIKE:-}"
    if [[ $FAMILY == *arch* ]]; then
        mapfile -t PKGS < <(pacman -Qq v4l2loopback-dkms gpu-screen-recorder 2>/dev/null)
        if ((${#PKGS[@]})); then
            ui_note "${PKGS[*]}"
            # Un paquet dont un autre programme a besoin est refusé par pacman : rien ne casse.
            ui_run "pacman -Rns" sudo pacman -Rns --noconfirm "${PKGS[@]}" \
                || ui_warn "Certains paquets sont utilisés par d'autres programmes : gardés."
        else
            ui_ok "Aucun paquet à retirer"
        fi
    elif [[ $FAMILY == *debian* || $FAMILY == *ubuntu* ]]; then
        mapfile -t PKGS < <(dpkg-query -W -f='${Package} ${Status}\n' v4l2loopback-dkms 2>/dev/null \
                            | awk '/install ok installed/ {print $1}')
        if ((${#PKGS[@]})); then
            ui_note "${PKGS[*]}"
            ui_run "apt-get remove" sudo apt-get remove -y "${PKGS[@]}" || ui_warn "Retrait des paquets impossible."
        else
            ui_ok "Aucun paquet à retirer"
        fi
        if command -v flatpak >/dev/null && flatpak info --user com.dec05eba.gpu_screen_recorder >/dev/null 2>&1; then
            ui_run "gpu-screen-recorder (Flathub)" \
                flatpak uninstall --user -y --noninteractive com.dec05eba.gpu_screen_recorder || true
            [[ -f $GSR_WRAPPER ]] && grep -qE "$GSR_MARK" "$GSR_WRAPPER" && rm -f "$GSR_WRAPPER"
        fi
    else
        ui_warn "Distribution non reconnue : paquets système laissés en place."
    fi
fi

# --- récapitulatif ------------------------------------------------------------------------
lines=("${GREEN}${B}Désinstallé en $(ui_duration $((SECONDS - UI_START)))${R}" "")
[[ -d $MEETINGS ]] && lines+=("Gardé : $(short "$MEETINGS") ($(size "$MEETINGS"))")
[[ -d $LOOPS ]] && lines+=("Gardé : $(short "$LOOPS") ($(size "$LOOPS"))")
((PURGE)) || lines+=("Gardés : tes réglages (--purge pour les retirer aussi)")
lines+=("" "Réinstaller : ${BLUE}scripts/install.sh${R}")
ui_box "Meeting Companion est désinstallé" "${lines[@]}"
if ((${#UI_WARNINGS[@]})); then
    printf '  %sÀ regarder :%s\n' "$B" "$R"
    for w in "${UI_WARNINGS[@]}"; do printf '  %s!%s %s\n' "$YELLOW" "$R" "$w"; done
    printf '\n'
fi
