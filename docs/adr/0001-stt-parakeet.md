# ADR 0001 : Parakeet, moteur de transcription par défaut

- Statut : accepté
- Date : 2026-10-27

## Contexte

En direct, le texte doit s'afficher vite, sur un portable sans carte graphique. Whisper
`small` tient ce rythme mais se trompe souvent en français.

Mesures sur un i7-13620H, texte français de 16 s lu par une voix de synthèse (espeak-ng) :

| Moteur | Temps | Mots faux |
|---|---|---|
| Whisper `small` (Vulkan) | 3,5 s | 50 % |
| Whisper `large-v3-turbo` | 9,2 s | 23 % |
| **Parakeet TDT 0.6B v3 int8** | **0,6 s** | **20 %** |
| Parakeet TDT 0.6B v3 fp32 | 0,85 s | 21 % |

## Options envisagées

1. **Parakeet int8 par sherpa-onnx (retenue).** Modèle officiel, calcul dans le programme.
   La même bibliothèque sert déjà à la détection et à la séparation des voix.
2. **Parakeet fp32.** 2,4 Go, plus lent, pas plus juste.
3. **NeMo et PyTorch.** Plusieurs Go de dépendances.
4. **Whisper `large-v3-turbo` en direct.** 5,4 s de calcul par phrase sur le processeur.
5. **Garder Whisper `small`.** Trop d'erreurs en français.

## Décision

- `stt.model = "parakeet"` par défaut. Le même réglage accepte les modèles Whisper.
- Le modèle (≈ 640 Mo) vient de Hugging Face, à une révision fixée. La taille des fichiers
  est vérifiée avant le chargement : sherpa-onnx peut quitter le programme entier sur un
  fichier abîmé.
- **Repli** : si Parakeet manque ou ne démarre pas, la réunion démarre avec Whisper `small`.
- **Après l'appel**, la retranscription haute qualité reste faite par Whisper
  `large-v3-turbo`.

### Filet Whisper

Sur 32 phrases de synthèse, Parakeet seul en a rendu 1 vide et 3 en anglais (« D'accord. »
devient « Not on. »). On ne peut pas lui imposer la langue.

Whisper `small` reste donc chargé à côté et ne reprend que les phrases suspectes :

- Parakeet rend un texte vide pour une phrase d'au moins 0,4 s ;
- la langue réglée est le français, et le texte n'a pas l'air français (mots-outils anglais,
  écriture non latine).

Si Whisper échoue ou ne rend rien, le texte de Parakeet est gardé. Le filet ne télécharge
jamais rien pendant une réunion.

Résultat sur les mêmes 32 phrases : aucune vide, aucune en anglais. Calcul médian de 0,20 s
par phrase, 0,58 s au plus quand le filet intervient.

### Relecture sur carte graphique

Le filet ne voit pas tout : Parakeet passe parfois à un pseudo-anglais qu'il ne repère pas.
Quand Whisper tourne sur une carte graphique, `large-v3-turbo` relit donc chaque phrase d'au
moins 1 s. Les chiffres sont dans [Réunions](../REUNIONS.md#performances-mesurées).

## Conséquences

- Le direct est plus rapide et bien plus juste, sans carte graphique.
- Il faut 640 Mo de disque de plus, et environ 1 Go de mémoire pour Parakeet, en plus de
  Whisper `small`.
- La langue choisie et les mots à bien écrire ne s'appliquent qu'aux phrases traitées par
  Whisper.
- Une phrase vraiment anglaise, dans une réunion réglée en français, est traduite ou
  approximée par le filet. Le réglage « détection automatique » l'évite.
- Une phrase française très courte, sans mot-outil, échappe au contrôle de langue.
