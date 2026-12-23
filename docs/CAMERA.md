# Caméra

L'espace **Caméra** de Meeting Companion crée une **boucle vidéo** de toi à partir d'un
enregistrement (ta vignette dans l'appli de visio, ou ta webcam). Une **caméra virtuelle**
diffuse ensuite ta webcam en direct, ou cette boucle quand tu t'absentes. Elle s'utilise dans
Teams, Zoom, Meet, Discord…

> Pendant ton absence, les autres voient un enregistrement, pas toi. Dis aux participants
> quand une boucle est montrée à la place de ta caméra en direct.

Linux seulement pour l'instant, sous X11 ou Wayland. Installation générale :
[README](../README.md#installation).

## « Je m'absente »

1. **Caméra** (en bas de la barre latérale) → interrupteur **Ma caméra**. La première fois,
   le système demande le mot de passe administrateur, pour créer la caméra virtuelle.
2. Dans l'appli de visio, choisis la caméra « Integrated Camera ».
3. **« Je m'absente »** (en haut à droite, ou `Alt+A`) passe sur la boucle. **« Je suis de
   retour »**, au même endroit, revient sur ta webcam.

Ce qui se passe au changement :

- **Coupure nette** par défaut. Un fondu est possible avec le réglage `fade_s`.
- **La coupure attend ta pose.** La boucle démarre sur son image la plus proche de ta
  position ; sa lumière et ses couleurs sont ajustées sur le direct. Si ta pose ne
  correspond à aucune image, l'appli attend, 8 s au plus, puis coupe quand même. Même attente
  au retour.
- **Pendant l'absence, ta webcam est fermée** : son voyant s'éteint. Au retour, la boucle
  reste affichée jusqu'à la première vraie image.
- **Si la webcam se débranche** ou est prise par une autre appli, la boucle prend le relais.
- **Sans webcam**, l'interrupteur devient « Ma boucle comme caméra » et diffuse la boucle
  seule.

La boucle utilisée est la plus récente, ou celle choisie dans **Pendant mes absences**.

## Créer une boucle

1. Choisis la source (**Ma vignette de visio** ou **Ma webcam**) et la durée : 1, 2, 5, 10 ou
   15 minutes. 10 minutes est conseillé.
2. Clique sur **Enregistrer**.
   - Pour la vignette, mets-la en grand et ne bouge plus la fenêtre. Le système peut
     demander quel écran partager. « Choisir une zone de l'écran » limite la capture.
   - « Terminer l'enregistrement maintenant » garde ce qui est déjà filmé. « Annuler »
     abandonne tout.
3. Si plusieurs vignettes sont trouvées, clique sur la tienne.
4. L'appli cherche le passage le plus calme, construit la boucle et la vérifie.

Reste dans ta position habituelle, sans geste ample : la boucle ne peut pas montrer une pose
qu'elle ne contient pas, et les gestes se rejouent à l'envers une fois sur deux.

**Mes boucles** montre la durée et le verdict de chaque boucle ; un clic sur l'image ouvre
l'aperçu. **Mes enregistrements** garde les vidéos entières : tu peux refaire une boucle sans
refilmer.

**Pendant une réunion transcrite**, tu peux filmer et préparer une boucle : l'analyse et
l'encodage passent en priorité basse. Si la caméra virtuelle diffuse déjà ta webcam,
l'enregistrement se fait depuis elle.

**Fermer la fenêtre** arrête la diffusion lancée depuis elle, après confirmation. Une
diffusion lancée au terminal continue. « Retirer la caméra » supprime la caméra virtuelle,
quand rien n'est diffusé.

## Dans le terminal

```bash
meeting-companion away      # je m'absente : la caméra virtuelle passe sur ta boucle
meeting-companion back      # retour à la webcam (démarre la diffusion s'il le faut)
meeting-companion stop      # arrête la diffusion ; la caméra virtuelle reste
```

Ces commandes marchent fenêtre fermée. Associe `away` et `back` à des raccourcis clavier de
ton bureau, avec le chemin complet (`/home/ton-nom/.local/bin/meeting-companion away`) :
certains bureaux ne cherchent pas dans `~/.local/bin`.

Pour voir ce que reçoit l'appli de visio : `ffplay -f v4l2 /dev/video42`.

## Bon à savoir

- **Miroir** : une appli de visio t'affiche ta propre vidéo en miroir. Une boucle tirée d'une
  capture d'écran est donc retournée. Le fichier paraît inversé dans un lecteur vidéo ;
  l'aperçu de l'appli le montre dans le bon sens.
- **Qualité** : plus ta vignette est grande pendant l'enregistrement, plus l'image est nette.
- **Fichiers** : tout reste dans `~/.local/share/meeting-companion/camera/`. L'appli ne les
  envoie nulle part.

## Réglages

Section `[camera]` de `~/.config/meeting-companion/config.toml` (modèle :
[`config.example.toml`](../config.example.toml)), ou variables
`MEETING_COMPANION_CAMERA_<CLÉ>`.

| Réglage | Défaut | Rôle |
|---|---|---|
| `data_dir` | `~/.local/share/meeting-companion/camera` | enregistrements et boucles |
| `video_nr` | `42` | numéro de la caméra virtuelle (`/dev/video42`) |
| `card_label` | `Integrated Camera` | nom affiché dans l'appli de visio |
| `height`, `fps`, `crf` | `720`, `30`, `18` | hauteur, images par seconde et qualité x264 |
| `chunk` | `5` | durée des morceaux inversés (s) ; plus petit = moins de mémoire |
| `webcam`, `webcam_size` | `/dev/video0`, `1280x720` | webcam réelle |
| `screen_backend` | selon la session | force `x11`, `wlroots` ou `portal` |
| `tile` | `0` (demander) | vignette prise sans demander (1 = la plus grande) |
| `min_clean_s` | `20` | plus court passage propre accepté (s) |
| `loop_s` | `20` | durée du passage repris ; la boucle dure deux fois plus |
| `fade_s` | `0` | durée du fondu (s) ; 0 = coupure nette |

## Installation détaillée

`scripts/install.sh` installe tout, sauf avec `--no-camera`. À la main :

| Rôle | Ubuntu / Debian | Arch |
|---|---|---|
| Vidéo | `ffmpeg` | `ffmpeg` |
| Caméra virtuelle | `v4l2loopback-dkms`, `linux-headers-$(uname -r)` | `v4l2loopback-dkms`, en-têtes de ton noyau (`linux-headers`, `linux-lts-headers`…) |
| Outils V4L2 | `v4l-utils` | `v4l-utils` |
| Aperçu des boucles (décodeur H.264) | `gstreamer1.0-libav` | `gst-libav` |

### Capture d'écran selon le bureau

| Session | Outils |
|---|---|
| X11 | `ffmpeg`, `xdpyinfo` ; `slop` pour choisir une zone |
| Wayland : Sway, Hyprland et autres bureaux wlroots | `wf-recorder`, `slurp` |
| Wayland : GNOME, KDE Plasma, COSMIC, Budgie… | `gpu-screen-recorder` |

Pour `gpu-screen-recorder`, le script passe par l'AUR sur Arch (`yay`, `paru`, sinon
`makepkg`) et par Flathub ailleurs, avec une petite commande dans `~/.local/bin` qui lance le
flatpak. À la main :

```bash
yay -S gpu-screen-recorder                                          # Arch
flatpak install --user flathub com.dec05eba.gpu_screen_recorder     # ailleurs, puis :
printf '#!/bin/sh\nexec flatpak run --command=gpu-screen-recorder com.dec05eba.gpu_screen_recorder "$@"\n' \
  > ~/.local/bin/gpu-screen-recorder && chmod +x ~/.local/bin/gpu-screen-recorder
```

Sans lui, la boucle depuis la webcam marche toujours.

### Caméra virtuelle (v4l2loopback)

Allumer **Ma caméra** (ou `meeting-companion back`) charge le module à la demande, avec les
droits administrateur :

```bash
sudo modprobe v4l2loopback devices=1 video_nr=42 card_label="Integrated Camera" exclusive_caps=1
```

`exclusive_caps=1` est nécessaire pour que Chrome et Chromium (donc Teams ou Meet dans le
navigateur) voient la caméra.

**Charger le module au démarrage** (facultatif, évite le mot de passe) :

```bash
echo v4l2loopback | sudo tee /etc/modules-load.d/v4l2loopback.conf
echo 'options v4l2loopback devices=1 video_nr=42 card_label="Integrated Camera" exclusive_caps=1' \
  | sudo tee /etc/modprobe.d/v4l2loopback.conf
```

**Secure Boot (Ubuntu)** : si `modprobe` répond « Key was rejected by service », le module
n'est pas signé. Ubuntu propose d'enregistrer une clé (MOK) pendant l'installation du paquet :
redémarre, choisis « Enroll MOK » et saisis le mot de passe choisi.

## Architecture

```
rust/crates/mc-core/src/camera/
├── capture.rs    enregistrement de la webcam et de l'écran
├── analyze.rs    analyse : trouver les vignettes, le passage propre, vérifier la boucle
├── build.rs      construction de la boucle, image d'aperçu, planche
├── pipeline.rs   enchaînement des étapes, bibliothèque des boucles
├── vcam.rs       caméra virtuelle : charger, diffuser, arrêter
├── mixer.rs      mélangeur : seul à écrire dans la caméra virtuelle
├── jobs.rs       commandes de l'écran Caméra, un travail à la fois
├── doctor.rs     vérifications (meeting-companion diagnostic)
└── media.rs      ffmpeg et ffprobe annulables, métadonnées
rust/app/ui/camera.js    l'écran Caméra
```

Le mélangeur est un processus à part : l'appli se relance elle-même
(`meeting-companion camera.mixer …`, jamais à la main). La diffusion peut donc continuer
fenêtre fermée. On lui parle par `mixer.json` et le signal SIGUSR1 ; son état est dans
`play.json`.

### Étapes et fichiers

```
enregistrement ─► capture_<date>.mp4 ou webcam_<date>.mp4, et .meta (source, miroir)
vignettes ──────► .tiles.json, .tiles.png     (capture d'écran seulement)
passage propre ─► .clean.json
boucle ─────────► .loop.mp4
vérification ───► .loop.verify.json, .loop.sheet.jpg, .loop.thumb.jpg
```

L'enregistrement est toujours gardé brut : recadrage et miroir se décident après.

### Trouver les vignettes

Sur environ 120 images réparties dans l'enregistrement :

1. L'interface de l'appli de visio ne bouge pas, la vidéo bouge toujours un peu. On mesure
   donc la variation de chaque pixel.
2. La bande des vignettes est la plus longue suite de lignes où plus de 15 % des pixels
   bougent.
3. Deux vignettes sont séparées par des colonnes presque immobiles **et** de la couleur du
   fond. Un mur uni est presque immobile lui aussi : il faut les deux conditions.
4. Sur l'image moyenne, la vidéo devient floue mais un texte incrusté (nom, micro) reste
   net : ces lignes sont exclues du recadrage.

### Trouver le passage propre

Chaque image est réduite puis comparée aux autres :

| Mesure | Problème détecté |
|---|---|
| grand écart avec l'image type | mise en page changée, fenêtre déplacée |
| grand écart entre deux images | coupure franche |
| pixels très différents dans la bande du haut | notification, bandeau |
| deux coupures à moins de 30 s | élément apparu puis disparu : l'entre-deux est écarté |

Une seconde de marge est retirée autour de chaque problème. Dans les passages restants d'au
moins `min_clean_s`, on garde les `loop_s` secondes où la pose varie le moins.

### Construire et vérifier la boucle

Le passage est joué à l'endroit puis à l'envers : la dernière image rejoint la première, sans
saut. ffmpeg garde en mémoire toute vidéo qu'il inverse ; l'inversion se fait donc par
morceaux de `chunk` secondes.

La vérification relit la boucle : sauts, raccord entre la fin et le début, écart à l'image
type, incrustations, images figées.

## Limites

- Seule la bande principale de vignettes est analysée, pas une grille à plusieurs rangées.
- La caméra virtuelle demande les droits administrateur, au moins à sa création.
- La caméra n'est pas disponible sous Windows.
