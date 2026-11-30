# audiobridge

Pont audio réseau à basse latence entre macOS et Linux, en Rust. Conçu pour un câble
Ethernet direct entre les deux machines, à côté de Deskflow/Waynergy.

```
 [machine qui ENVOIE]                                [machine qui JOUE]
 entrée audio ──► ring buffer ──► UDP (PCM brut) ──► tampon anti-gigue ──► sortie au choix
 (BlackHole, monitor PipeWire)    paquets de 2 ms    ~8 ms, compensation de dérive d'horloge
        ▲                                      ▲
        └──── découverte automatique mDNS ─────┘  (aucune IP à configurer, même en 169.254.x.x)
```

Le sens est libre : `send` et `receive` marchent sur les deux OS.

## Installation (macOS et Linux, via Homebrew)

```bash
brew install nexgear75/tap/audiobridge

audiobridge devices                          # repère tes entrées/sorties
audiobridge init receive                     # sur la machine qui joue le son
audiobridge init send                        # sur celle qui l'envoie
$EDITOR ~/.config/audiobridge/config.toml    # choisis device / output, buffer…
brew services start audiobridge              # en fond, relancé au démarrage de la session
```

Mise à jour sur les deux machines : `brew upgrade audiobridge` (le service redémarre tout seul).
Logs : `$(brew --prefix)/var/log/audiobridge.log`.

## Itérer : publier une nouvelle version

```bash
# 1. coder, tester en local
cargo run -- receive ...            # ou: cargo install --path . pour l'essayer « en vrai »
# 2. décrire les changements sous « ## [Unreleased] » dans CHANGELOG.md, commit
# 3. publier
scripts/release.sh 0.2.0
```

`release.sh` change la version, date le CHANGELOG, crée le tag et pousse. GitHub Actions
compile alors les 4 binaires (macOS arm64/x86_64, Linux x86_64/arm64), crée la release,
met à jour la formule dans `Nexgear75/homebrew-tap` et vérifie un vrai `brew install`
sur macOS et Linux. Environ 5 minutes plus tard, `brew upgrade audiobridge` sur chaque machine.

## Utilisation manuelle

```bash
audiobridge devices                 # liste les entrées/sorties

# machine qui joue le son (ex. la tour avec les enceintes) :
audiobridge receive --output "KT_USB" --buffer-ms 8

# machine qui envoie :
audiobridge send --device BlackHole            # trouve le récepteur tout seul
audiobridge send --peer 169.254.10.2:47800     # ou adresse explicite
```

### Réglages qualité / latence

| Option | Effet |
|---|---|
| `send --codec pcm16 \| pcm-f32` | 16 bits (1,5 Mbit/s) ou flottant 32 bits sans perte (3 Mbit/s) |
| `send --sample-rate 48000 \| 96000` | fréquence d'échantillonnage |
| `send --frame-ms 1..3` | audio par paquet : plus petit = moins de latence |
| `receive --buffer-ms 4..20` | tampon anti-gigue : **c'est le principal réglage de latence** |
| `--buffer-frames 64 \| 128` | buffer matériel de la carte son (les deux côtés) |

Le récepteur affiche toutes les 5 s : paquets, pertes, coupures, remplissage du tampon.
Si le compteur « sous-alimentations » augmente, monte `--buffer-ms`.

### Capturer le son système

- **macOS → Linux** : installe [BlackHole 2ch](https://github.com/ExistentialAudio/BlackHole), choisis-le
  comme sortie du Mac (ou dans un « périphérique à sorties multiples »), puis `send --device BlackHole`.
- **Linux → macOS** : rien à faire. `audiobridge send` crée une sortie virtuelle « AudioBridge »,
  en fait la sortie par défaut tant qu'il tourne (les applis y basculent), et rétablit l'ancienne
  à l'arrêt. Elle a son propre volume, indépendant des enceintes de la tour : tu peux couper
  celles-ci sans couper le son envoyé au Mac. `--keep-default-output` pour choisir la sortie toi-même.

### Lancement automatique et invisible

- Le plus simple : `brew services start audiobridge` (launchd sur macOS, systemd `--user` sur Linux).
- Sans Homebrew : `scripts/audiobridge.service` (systemd) et `scripts/com.audiobridge.plist` (launchd).
- `audiobridge-follow-deskflow <args>` (`scripts/follow-deskflow.sh`) démarre audiobridge quand une session Deskflow (TCP 24800)
  est établie et l'arrête quand elle se coupe.

L'émetteur cherche le récepteur en continu : l'ordre de démarrage n'a pas d'importance.

## Budget de latence (48 kHz, câble direct)

| Étape | Typique |
|---|---|
| buffer de capture | 1,3 – 2,7 ms (64–128 frames) |
| paquet | 2 ms |
| réseau gigabit direct | < 0,2 ms |
| tampon anti-gigue | 4 – 8 ms |
| buffer de sortie | 1,3 – 2,7 ms |
| **Total** | **≈ 9 – 15 ms** |

## Feuille de route

1. **Capture native sur macOS sans BlackHole** : Core Audio Process Taps (macOS 14.2+), via `objc2-core-audio`.
2. **Capture PipeWire native** (crate `pipewire`) : un nœud « AudioBridge » visible dans le sélecteur de sortie de GNOME/KDE.
3. Codec Opus optionnel (pour le Wi-Fi), rééchantillonnage (`rubato`) quand les fréquences diffèrent.
4. Appairage par clé partagée, binaire `audiobridge daemon` avec fichier de config.
