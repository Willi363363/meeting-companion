#!/usr/bin/env bash
# Installation de zéro dans une machine vierge, comme le ferait un nouvel utilisateur.
#
# À lancer en root dans un conteneur Ubuntu ou Arch, le dépôt monté en lecture sur /src :
#   docker run --rm -v "$PWD":/src:ro ubuntu:24.04 bash /src/scripts/ci/test-install.sh
#   docker run --rm -v "$PWD":/src:ro archlinux:latest bash /src/scripts/ci/test-install.sh
#
# Vérifie : installation sans erreur (compilation comprise), commande trouvée dans un nouveau
# terminal, icône du menu créée, mc-whisper à côté de meeting-companion, et la vérification de l'appli.
# Sans la caméra par défaut (--no-camera) : un module noyau ne se compile pas dans un
# conteneur, dont le noyau est celui de la machine hôte.
set -euo pipefail

if [[ $(id -u) == 0 ]]; then
    . /etc/os-release
    if [[ "$ID ${ID_LIKE:-}" == *arch* ]]; then
        # Mise à jour complète : l'image peut être plus ancienne que les dépôts, et Arch refuse
        # les mises à jour partielles (« could not satisfy dependencies »).
        pacman -Syu --noconfirm --needed sudo git >/dev/null
    else
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -q >/dev/null
        apt-get install -y -q sudo git >/dev/null
    fi
    id testeur >/dev/null 2>&1 || useradd -m -s /bin/bash testeur
    echo "testeur ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testeur
    exec su - testeur -c "DEBIAN_FRONTEND=noninteractive INSTALL_ARGS='${INSTALL_ARGS:---no-camera}' bash /src/scripts/ci/test-install.sh"
fi

git config --global --add safe.directory '*'
git clone -q /src ~/meeting-companion
cd ~/meeting-companion
# shellcheck disable=SC2086
scripts/install.sh ${INSTALL_ARGS:---no-camera}
env -i HOME="$HOME" USER="$USER" TERM=dumb bash -lic 'command -v meeting-companion' >/dev/null || { echo "ÉCHEC : meeting-companion introuvable dans un nouveau terminal"; exit 1; }
export PATH="$HOME/.local/bin:$PATH"
grep -q '^StartupWMClass=meeting-companion$' ~/.local/share/applications/meeting-companion.desktop || { echo "ÉCHEC : pas d'icône dans le menu"; exit 1; }
meeting-companion --version
# Pas de son ni de caméra dans un conteneur : la vérification signale ce qui manque (code 1),
# on regarde seulement que mc-whisper et ffmpeg sont trouvés.
out="$(meeting-companion diagnostic 2>&1 || true)"
echo "$out"
grep -q "✔ mc-whisper" <<<"$out" || { echo "ÉCHEC : mc-whisper introuvable"; exit 1; }
grep -q "✔ ffmpeg avec Opus" <<<"$out" || { echo "ÉCHEC : ffmpeg sans Opus"; exit 1; }
rm -f ~/meeting-companion-diagnostic-*.txt
echo "INSTALLATION OK"
