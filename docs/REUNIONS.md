# Réunions

L'espace **Réunion** de Meeting Companion transcrit un appel **en direct** (ton micro et le
son des autres), répond à tes **questions par l'IA** pendant l'appel, et écrit une
**synthèse** à la fin : résumé, décisions, actions, points importants, questions ouvertes.

Installation et vue d'ensemble : [README](../README.md). Linux seulement pour l'instant, avec
PipeWire ou PulseAudio. Aucune carte graphique n'est nécessaire.

> **Consentement.** Préviens **tous les participants** avant de transcrire ou d'enregistrer
> une réunion, et obtiens leur accord si le contexte l'exige. En France, enregistrer une
> conversation à l'insu des personnes est une atteinte à la vie privée. L'écran de départ le
> rappelle.

- [Utilisation](#utilisation)
- [Moteur de transcription](#moteur-de-transcription)
- [Après la réunion](#après-la-réunion)
- [Choisir l'IA](#choisir-lia)
- [Performances mesurées](#performances-mesurées)
- [Architecture](#architecture)
- [Configuration](#configuration)
- [Dépannage](#dépannage)

## Utilisation

### Premier lancement

Un **accueil** demande ton prénom, une clé d'IA s'il n'y en a pas, et teste le son pendant
3 s (rien n'est enregistré). Tu peux le revoir dans Réglages → Aide et diagnostic. En même
temps, les modèles de transcription qui manquent se téléchargent en fond.

### Les écrans

| Écran | Contenu |
|---|---|
| **Barre latérale** | recherche, **Nouvelle réunion**, **Rapport de la semaine**, séance en cours, réunions passées groupées par date, puis **Documents**, **Caméra** et **Réglages**. `Alt+S` la masque |
| **Nouvelle réunion** | appel détecté, avec « Transcrire cet appel » ; titre, sujet, langue, mots à bien écrire, **Réunion confidentielle** ; profil et documents dans « Plus d'options » ; vérification du micro, du son, de la transcription et de l'IA ; « Démarrer la transcription » ; « Importer… » |
| **Réunion en cours** | la transcription au centre, tes notes, et chaque question à l'IA épinglée à son heure ; l'assistant à droite ; chrono, pause et arrêt en haut |
| **Réunion passée** | onglets **Synthèse**, **Transcription** et **Questions** ; menu **Partager** ; menu **…** pour refaire la synthèse, retranscrire en haute qualité ou supprimer |
| **Recherche** | taper filtre les titres ; Entrée cherche dans toutes les transcriptions et synthèses, sans tenir compte des accents ni des majuscules. « Demander à l'IA » répond à partir de toutes tes réunions |
| **Réglages** | Général, Son, Transcription, IA, Partage, Aide et diagnostic |

Une appli compte comme un appel quand elle joue du son **et** capte le micro : une simple
vidéo ne déclenche rien.

**Fermer la fenêtre quitte l'appli.** Si un enregistrement, une synthèse ou une
retranscription tourne, elle demande d'abord confirmation. Un enregistrement en cours
s'arrête proprement et sa transcription est gardée ; une synthèse ou une retranscription est
abandonnée. Relancer l'appli n'ouvre pas de deuxième fenêtre.

### Pendant l'appel

- **L'assistant** répond à tes questions, fait le point, et résume la réunion toutes les
  5 minutes s'il y a du nouveau (jamais avec Ollama). Tu peux changer d'IA en pleine réunion.
- **Suggestions** (option) : l'IA propose une réponse quand les autres posent une question.
- **Question à la voix** (`Alt+V`) : parle, puis appuie encore pour envoyer. Pendant ce
  temps, ton micro n'est ni transcrit ni enregistré dans la réunion. **Coupe ton micro dans
  l'appli de visio** avant, sinon les autres t'entendent.
- **Mots à bien écrire** : noms propres et jargon, à donner avant de démarrer. Whisper s'en
  sert, Parakeet les ignore.
- **Langue** : français par défaut, anglais, ou détection automatique pour une réunion mixte.
  Ce choix vaut pour Whisper ; Parakeet reconnaît la langue seul, phrase par phrase.

### Qui est qui

« Moi » est ton micro. « Eux » est le son de l'ordinateur, donc tous les autres participants
ensemble. Si une appli de visio est en cours, Meeting Companion suit la sortie et le micro
qu'elle utilise ; sinon ceux par défaut. Tu peux les choisir dans Réglages → Son.

- **Sur haut-parleurs**, le micro est ignoré pendant que les autres parlent, pour éviter
  l'écho. **Au casque** (détecté automatiquement), tu peux parler en même temps qu'eux.
- **Changement de casque ou de micro** : l'appli vérifie les périphériques toutes les 3 s et
  suit le changement, sans décaler l'audio.
- **Si la transcription ne répond plus**, elle est relancée, 3 fois au plus en 5 minutes.

### Raccourcis

| Touches | Action | Touches | Action |
|---|---|---|---|
| `Alt+Q` | question à l'IA | `Alt+H` | chercher dans tes réunions |
| `Alt+V` | question à la voix | `Alt+C` | caméra |
| `Alt+N` | note | `Alt+R` | réglages |
| `Alt+F` | faire le point | `Alt+S` | barre latérale |
| `Alt+P` | pause, reprise | `Alt+A` | je m'absente, je suis de retour |
| `Échap` | fermer | `Ctrl +`, `Ctrl −`, `Ctrl 0` | taille du texte (80 à 300 %) |

### Réunion confidentielle

Avec l'interrupteur **Réunion confidentielle**, seule l'IA **locale** (Ollama) est permise
pour cette réunion, et le choix est gardé dans `session.json`. Questions, synthèse, recherche
par l'IA et rapport de la semaine n'envoient rien d'elle en ligne. Sans Ollama, ces fonctions
s'abstiennent pour elle ; ses actions restent listées dans le rapport.

La transcription, elle, est toujours faite sur ta machine.

### Fichiers produits

Un dossier par réunion, `~/Reunions/<date>_<heure>/`, lisible par toi seul (droits 700) :

| Fichier | Contenu |
|---|---|
| `transcription.txt` | `[HH:MM:SS] Eux : …`, `Moi`, `Note` ; écrit sur le disque ligne par ligne |
| `transcription-direct.txt` | la version du direct, gardée après une retranscription |
| `audio-eux.ogg`, `audio-moi.ogg` | l'audio en Opus, environ 11 Mo par heure et par piste ; du silence pendant les pauses |
| `audio.ogg` | la copie compressée d'un enregistrement importé |
| `qa.md` | tes questions et les réponses de l'IA |
| `synthese.md` | résumé, décisions, actions (qui, quoi, quand), points importants, questions ouvertes, notes |
| `session.json` | début et fin, périphériques, moteur, IA, latence mesurée, confidentialité |

Après un plantage, la transcription est déjà sur le disque : il suffit de « Refaire la
synthèse » dans le menu **…** de la réunion.

Tu peux ne pas garder l'audio (Réglages → Son). La retranscription n'est alors plus possible.

## Moteur de transcription

Par défaut, **Parakeet TDT 0.6B v3** (NVIDIA, version int8, par sherpa-onnx), sur le
processeur. Il est plus rapide et plus juste que Whisper `small` sur nos essais :
[mesures](#performances-mesurées), [raisons du choix](adr/0001-stt-parakeet.md).

À l'ouverture, l'appli télécharge ce qui manque dans `~/.local/share/meeting-companion/models/` :
Parakeet (≈ 640 Mo), Whisper `small` (≈ 190 Mo) et le détecteur de voix Silero (≈ 2 Mo). Une
réunion lancée avant la fin du téléchargement passe par Whisper dès qu'il est là.

- **Filet Whisper** : Whisper `small` reprend une phrase quand Parakeet la rend vide (à
  partir de 0,4 s) ou quand, en français, le texte n'a pas l'air français.
- **Relecture sur carte graphique** : si Whisper tourne sur la carte et que `large-v3-turbo`
  est déjà téléchargé, il relit chaque phrase d'au moins 1 s. Son texte remplace celui de
  Parakeet, sauf s'il est vide, bien plus court, grossier ou une invention connue de Whisper.
  Sans carte, pas de relecture : ce serait trop lent.
- **Repli** : si Parakeet manque ou ne démarre pas, la réunion démarre avec Whisper `small`
  et le journal dit pourquoi.
- **Choisir Whisper** : Réglages → Transcription → « Pendant l'appel », ou `model = "small"`
  dans la section `[stt]`.

Parakeet reconnaît 25 langues européennes, mais on ne peut ni lui imposer la langue, ni lui
donner des mots à bien écrire. Pour que ces deux réglages comptent partout, choisis un
modèle Whisper.

Whisper (whisper.cpp) tourne dans un programme à part, `mc-whisper`, installé à côté de
`meeting-companion`. Il reste chargé pendant la réunion et peut être arrêté net.

Modèle Parakeet : NVIDIA, licence CC-BY-4.0. Conversion ONNX : projet k2-fsa/sherpa-onnx.

### Carte graphique

Avec une carte dédiée NVIDIA ou AMD, Whisper peut tourner dessus par Vulkan, avec le pilote
déjà installé. Il faut `mc-whisper-gpu`, que `scripts/install.sh` compile quand il trouve une
telle carte. Réglages → Transcription → **Calcul de Whisper** (`device` dans `[stt]`) :

- **Automatique** (`auto`, par défaut) : la carte dédiée, **sur secteur seulement** ; sinon
  le processeur ;
- **Carte graphique** (`gpu`) : la carte, même sur batterie ;
- **Processeur** (`cpu`) : jamais la carte.

La ligne sous le réglage dit ce qui sert vraiment. Si la carte ne démarre pas, Whisper
repasse sur le processeur et le journal le dit.

## Après la réunion

### Retranscription haute qualité

En direct, la vitesse passe avant tout. Après l'appel, Whisper `large-v3-turbo` (≈ 570 Mo,
téléchargé au premier usage) relit l'audio par blocs de 25 s, sans les silences. Chaque
phrase est replacée à son heure et tes notes sont gardées.

Réglage coché par défaut : à l'arrêt, une première synthèse, puis la retranscription en fond
et une nouvelle synthèse. Démarrer une autre réunion l'interrompt. Tu peux la relancer avec
« Retranscrire en haute qualité ».

### Importer un enregistrement

Bouton « Importer… » de « Nouvelle réunion », ou fichier glissé sur la fenêtre. Formats :
mp3, m4a, wav, ogg, opus, flac, aac, wma, mp4, mkv, webm, mov, avi, 3gp. L'appli transcrit en
haute qualité, sépare les voix (« Voix 1 », « Voix 2 »…), puis écrit la synthèse. La date est
celle du fichier moins sa durée. L'original n'est pas modifié.

### Séparer les voix (expérimental)

« Eux » mélange tous les autres participants. Avec « Distinguer les voix » (Réglages →
Transcription), la retranscription les sépare en « Eux 1 », « Eux 2 »… Tu les nommes ensuite
dans l'onglet Transcription ; deux voix au même nom sont réunies. Une option le fait aussi
dès le direct, avec moins de certitude. Les voix qui font moins de 3 % de la parole sont
repliées.

Le modèle (TitaNet small, ≈ 40 Mo) se télécharge au premier usage. La retranscription est
plus longue avec cette option. Deux personnes confondues ? Baisse `voices_threshold`
(section `[live]`, 0,6 par défaut). Une personne coupée en deux ? Monte-le, ou donne le même
nom aux deux voix.

**Reconnaître les voix d'une réunion à l'autre** (option séparée, désactivée par défaut) :
quand tu nommes une voix, son empreinte est retenue, et l'appli la reconnaît aux
retranscriptions suivantes. Une empreinte vocale est une **donnée biométrique**. Elle reste
sur ta machine, dans `~/.local/share/meeting-companion/voix-connues.json`, lisible par toi
seul. « Oublier toutes les voix » efface tout. Préviens les personnes concernées avant de
l'activer.

### Partager et exporter

Le menu **Partager** d'une réunion permet de copier l'onglet affiché, de l'enregistrer en
Markdown, de l'imprimer ou d'en faire un PDF, de l'envoyer par mail, et d'exporter les
actions en liste à cocher ou leurs échéances en `.ics` pour ton agenda.

« Partager avec l'équipe » envoie la réunion à l'endroit choisi dans Réglages → Partage : un
dossier synchronisé, ou un dépôt git (copie dans `reunions/<date>/<réunion>/`, commit, push).
Par défaut, **seule la synthèse** part. La transcription part seulement si tu coches la case.

### Rapport de la semaine

En haut de la barre latérale. L'IA résume les synthèses de la semaine ; les actions et les
échéances sont reprises telles quelles, sans IA. Le rapport est enregistré dans
`~/Reunions/rapports/semaine-AAAA-Wnn.md`.

## Choisir l'IA

### Une clé Gemini gratuite

1. Crée une clé sur <https://aistudio.google.com/apikey> (compte Google).
2. Dans **Réglages → IA**, colle-la dans Gemini, puis « Enregistrer les clés ».

Tu peux ajouter une clé [OpenRouter](https://openrouter.ai/settings/keys) ou
[Groq](https://console.groq.com/keys). Quand un service refuse (quota, panne), l'appli passe
au suivant : Gemini Flash-Lite → Gemini Flash → OpenRouter → Groq.

Les clés restent dans `~/.config/meeting-companion/cles.env`, lisible par toi seul, et la
page ne les réaffiche jamais. Tu peux aussi les donner en variables d'environnement
(`GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `GROQ_API_KEY`).

### Les autres choix

| | Clés gratuites | LiteLLM | Ollama | Claude |
|---|---|---|---|---|
| Installation | une clé à coller | ton propre proxy local | `scripts/install.sh --ollama` | clé payante |
| Données | partent chez Google, OpenRouter ou Groq | partent chez le service choisi par ton proxy | rien ne quitte la machine | partent chez Anthropic |
| Hors-ligne | non | non | oui | non |

**Ordre en automatique** : proxy LiteLLM s'il tourne, sinon tes clés gratuites, sinon Ollama,
sinon pas d'IA. La transcription marche dans tous les cas.

- **Ollama** : modèle `qwen2.5:3b` par défaut, lancé en priorité basse et arrêté après usage.
  Ses réponses sont plus lentes et moins bonnes que celles des services en ligne.
- **LiteLLM** : proxy attendu sur le port 4000, clé lue dans `~/.config/litellm/master-key`.
- **Claude** : utilisé seulement si tu le choisis (menu « IA », ou `backend = "claude"` dans
  `[llm]`), avec la variable d'environnement `ANTHROPIC_API_KEY`.

> **Confidentialité.** Les offres gratuites peuvent conserver ce qu'on leur envoie et s'en
> servir pour améliorer leurs modèles. Une transcription contient les paroles des autres
> participants. Pour un sujet sensible, active « Réunion confidentielle ».

**Contre les inventions** : sous 40 mots prononcés, l'appli n'écrit pas de synthèse. Relis
quand même ce que l'IA écrit : elle peut se tromper.

## Performances mesurées

Mesures faites sur un portable (i7-13620H, 15 Go de mémoire), Arch, PipeWire. Sauf mention
contraire, elles datent d'une version antérieure de l'appli, avec les mêmes modèles et les
mêmes bibliothèques de calcul ; elles n'ont pas été refaites depuis. Chaque séance note sa
latence réelle dans `session.json`.

**Calcul par phrase**, sur le processeur, avec une voix de synthèse française :

| Moteur | Fils | Médiane | 90 % sous |
|---|---|---|---|
| **Parakeet TDT 0.6B v3 int8 (défaut)** | 6 | 0,20-0,21 s | 0,39-0,43 s |
| Parakeet TDT 0.6B v3 int8 | 4 | 0,35 s | non mesuré |
| Whisper `small` q5_1 | 6 | 0,84 s | 0,90 s |
| Whisper `small` q5_1 | 8 | 1,10 s | 1,23 s |
| Whisper `large-v3-turbo` q5_0 | 6 | 5,40 s | 7,71 s (trop lent en direct) |

**Justesse** sur un texte de 16 s : 50 % de mots faux avec `small`, 23 % avec
`large-v3-turbo`, 20 % avec Parakeet. Sur 32 phrases, Parakeet seul en rend 1 vide et 3 en
anglais ; avec le filet Whisper, aucune.

**De la fin de la phrase au texte affiché**, avec Whisper `small` : 1,24 s en médiane,
1,47 s au plus ; 2,65 s en médiane quand Ollama calcule en même temps. Une demi-seconde sert
à savoir que la phrase est finie.

**Carte graphique**, version actuelle, 10 min de français lu (LibriVox), `large-v3-turbo` en
blocs de 25 s :

| Calcul | 10 min d'audio |
|---|---|
| Processeur (6 fils) | 5 min 9 s |
| NVIDIA RTX 4060 Laptop (Vulkan) | 12 s |
| Puce Intel intégrée (Vulkan) | plus lent que le processeur |

**Relecture en direct**, version actuelle, 4 min de français lu, RTX 4060 : 7,4 % de mots
faux ou manquants au lieu de 53,8 % sans relecture, en prenant la retranscription haute
qualité comme référence. Latence médiane : 1,19 s au lieu de 0,75 s.

**Détection de voix**, sur un essai de 48 s mêlant voix, musique et bruit : Silero ne
déclenche aucune phrase à tort, le détecteur par énergie en déclenche 3 à 6.

**Séparation des voix**, sur deux enregistrements libres de Wikimedia Commons : dans une
interview de 6 min à deux voix, 3 questions du journaliste sur 4 retrouvées ; dans un
entretien de 37 min, 4 à 5 lignes sur 246 isolées à tort. Dans les deux cas, aucune phrase
attribuée à l'autre personne. Pas encore mesuré sur une réunion à plus de deux.

**IA** : réponse en 5 à 7 s avec Ollama `qwen2.5:3b`, contre 0,5 s par LiteLLM. Synthèse
d'une réunion de 1 h 45 avec Ollama : 20 min.

## Architecture

```
rust/crates/mc-core/src/
├── config.rs           réglages : défauts < config.toml < MEETING_COMPANION_*
├── events.rs           événements d'une séance (ligne, réponse de l'IA, état…)
├── audio/
│   ├── devices.rs      périphériques (pactl), appli de visio en cours, casque
│   ├── capture.rs      parec ou ffmpeg → son brut ; sauvegarde Opus
│   └── vad.rs          découpage en phrases (Silero, ou énergie)
├── stt/                transcription
│   ├── mod.rs          Parakeet, choix et repli, téléchargement des modèles
│   ├── guard.rs        filet Whisper et relecture
│   ├── whisper.rs      dialogue avec mc-whisper (rust/whisper-worker)
│   └── cleanup.rs      inventions connues de Whisper, répétitions
├── live/
│   ├── session.rs      la séance en direct (schéma ci-dessous)
│   ├── questions.rs    détection des questions des autres
│   ├── prompts.rs      consignes de l'IA pendant l'appel
│   └── stats.rs        latence
├── llm/                IA : free.rs (clés gratuites), openai.rs (LiteLLM), ollama.rs, claude.rs
├── transcript.rs       transcription en mémoire et sur le disque
├── recap.rs            synthèse (par parties si le contexte de l'IA est petit)
├── retranscribe.rs     retranscription haute qualité
├── voices.rs           séparation des voix
├── importer.rs         import d'un enregistrement
├── documents.rs        documents donnés à l'IA
├── meetings.rs         réunions passées : liste, lecture, recherche
├── history.rs          questions sur toutes les réunions, rapport de la semaine
├── store.rs            profils et clés
├── actions.rs          actions → liste à cocher et échéances .ics
├── share.rs            partage
├── soundcheck.rs       test du son
└── diagnostic.rs       vérification de l'installation
rust/app/src/
├── main.rs             fenêtre Tauri, protocole app://
├── hub.rs              commandes de la page, une séance à la fois
├── bridge.rs           enregistrer sous, copier, ouvrir un lien, choisir un fichier
└── cli.rs              commandes du terminal
rust/app/ui/            la page : HTML, CSS, JS, sans étape de compilation
```

```
capture « Eux » (sortie) ─┐                                   ┌─► écran + transcription.txt
                          ├─► file des phrases ─► Parakeet ───┤
capture « Moi » (micro) ──┘        (filet : Whisper)          └─► question des autres ? ─┐
                                                                                         ├─► IA ─► écran + qa.md
questions, notes, « Faire le point » ────────────────────────────────────────────────────┘
fin : transcription.txt ─► IA ─► synthese.md
```

La page envoie des commandes JSON (`{cmd: …}`) et reçoit des événements (`{type: …}`) par
l'IPC de Tauri, sans serveur local ni port ouvert.

Ce qui rend le direct rapide :

- les longs monologues sont coupés à 8,5 s, et un aperçu grisé s'affiche en attendant ;
- les aperçus ne sont calculés que quand le moteur est libre ;
- Whisper reste en mémoire et n'analyse qu'environ 9 s de contexte au lieu de 30 ;
- un seul fil de transcription : deux se partageraient les mêmes cœurs ;
- la synthèse et la retranscription tournent en fond.

## Configuration

Ce que tu choisis dans **Réglages** passe devant le reste. Les valeurs de départ et les
réglages avancés (anti-écho, découpage des phrases, seuil des voix…) s'écrivent dans
`~/.config/meeting-companion/config.toml` (modèle commenté :
[`config.example.toml`](../config.example.toml)) ou en variables d'environnement
(`MEETING_COMPANION_STT_MODEL=small`).

L'appli écrit elle-même `cles.env` et `partage.json` dans ce dossier, et `profils.json` dans
`~/.local/share/meeting-companion/`.

## Dépannage

Commence par `meeting-companion diagnostic`, ou Réglages → Aide et diagnostic → « Créer un
diagnostic ». Le fichier ne contient ni transcription, ni synthèse, ni clé.

| Symptôme | Piste |
|---|---|
| « Eux » ne transcrit rien | Réglages → Son : choisis la sortie où joue l'appel |
| Tout est transcrit deux fois | haut-parleurs et micro : mets un casque, ou augmente `echo_guard_s` (section `[audio]`) |
| « Parakeet ne démarre pas » | Whisper `small` a pris le relais. Laisse l'appli ouverte pour finir le téléchargement, ou relance-la |
| « Modèles de transcription non téléchargés » | pas de connexion, ou moins de 1 Go libre : nouvel essai à la prochaine ouverture |
| Un nom propre est mal écrit | Parakeet ignore les mots à bien écrire : choisis un modèle Whisper |
| « La transcription prend du retard » | modèle Whisper plus petit (`base`), ferme des applis, ou une IA en ligne au lieu d'Ollama |
| « Proxy LiteLLM injoignable » | `systemctl --user status litellm`, puis `systemctl --user start litellm` |
| Les modèles gratuits ont atteint leur quota | attends, ou choisis Ollama dans le menu IA |
| Phrases inventées sur du silence | ajoute-les à `HALLUCINATIONS` dans `rust/crates/mc-core/src/stt/cleanup.rs` |
| `pactl ne répond pas` | le serveur son ne tourne pas : `systemctl --user status pipewire-pulse` |
| Journaux | `~/.local/share/meeting-companion/` : `capture-*.log`, `opus-*.log`, `ollama.log` |
