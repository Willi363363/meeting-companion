# ADR 0002 : une appli de bureau en Rust avec Tauri 2

- Statut : accepté
- Date : 2026-11-10

## Contexte

L'appli tourne à côté d'une visio, souvent sur un portable. Elle doit se lancer vite, prendre
peu de mémoire et s'installer simplement. Les modèles de transcription passent par des
bibliothèques natives (sherpa-onnx, whisper.cpp).

## Options envisagées pour l'interface

1. **Tauri 2 (retenue).** Une fenêtre légère sur le moteur web du système : WebKitGTK sous
   Linux, WebView2 sous Windows. L'interface reste en HTML, CSS et JS.
2. **Electron.** Embarque Chromium : plus lourd en taille et en mémoire.
3. **Interface native (Slint, egui, Iced).** La plus légère, mais toute l'interface serait à
   refaire.
4. **Dioxus ou Wry seul.** Même moteur que Tauri, sans ses installeurs ni ses extensions.

## Décisions

### 1. Pas de serveur local

La page envoie des commandes JSON (`{cmd: …}`) et reçoit des événements (`{type: …}`) par
l'IPC de Tauri. Ses fichiers sont servis par un protocole propre à l'appli (`app://`). Aucun
port n'est ouvert.

### 2. Le travail séparé de la fenêtre

`mc-core` contient tout ce qui ne dépend pas de l'interface et se teste seul. `app` ne porte
que la fenêtre et la ligne de commande.

### 3. Deux processus à part

- **Whisper** (`mc-whisper`) : whisper.cpp et onnxruntime plantent quand ils sont liés dans
  le même programme. À part, on peut aussi l'arrêter net.
- **Le mélangeur de la caméra** : la diffusion continue si la fenêtre se ferme ou se
  recharge.

### 4. Une ligne de commande très courte

Tout se fait dans la fenêtre. Le terminal ne garde que ce qui sert sans elle :

- `away` et `back`, pour des raccourcis clavier du bureau. Deux commandes plutôt qu'une
  bascule : un raccourci ne remet jamais en direct par erreur ;
- `stop`, parce que `back` peut démarrer la diffusion. La caméra virtuelle reste en place :
  la retirer demande le mot de passe administrateur ;
- `diagnostic`, pour vérifier l'installation quand la fenêtre ne s'ouvre pas.

### 5. Pas de sauvegarde dans l'appli

La sauvegarde du système, un disque externe ou un dossier synchronisé font déjà ce travail
pour tous les fichiers. La documentation dit où sont les données.

### 6. Installation depuis le dépôt cloné

`scripts/install.sh` compile et installe l'appli. On met à jour par `git pull`, puis le même
script. Les installeurs et la mise à jour automatique viendront plus tard.

## Conséquences

- L'appli dépend du moteur web du système : l'affichage et la mémoire varient avec la version
  de WebKitGTK. Mesures : [code de l'appli](../../rust/README.md#mesurer-le-lancement-et-la-mémoire).
- La première installation compile tout, ce qui prend plusieurs minutes.
- La capture du son et la caméra sont propres à chaque système. Elles existent pour Linux et
  restent à écrire pour Windows.
