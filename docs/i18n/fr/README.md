<div align="center">

<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../../images/logo-full-dark.svg">
    <img src="../../images/logo-full.svg" alt="PassportSim" height="72">
  </picture>
</h1>

**Développez et déboguez le firmware du FoloToy AI Passport sans l'appareil.**<br>
Exécutez un firmware ESP-IDF non modifié dans votre navigateur ou sur votre ordinateur.

**Essayez-le en ligne : [passportsim.bugs.cc](https://passportsim.bugs.cc)**, sans rien installer.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](../../../LICENSE)
![Hosts](https://img.shields.io/badge/hosts-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg)
![Web](https://img.shields.io/badge/web-WebAssembly-654ff0.svg)
![MCP](https://img.shields.io/badge/agents-MCP-black.svg)

[English](../../../README.md) | [简体中文](../zh-CN/README.md) | [日本語](../ja/README.md) | **Français**

<img src="../../images/fr/web-simple.png" alt="PassportSim dans le navigateur : l'appareil émulé exécute la démo officielle, à côté de la carte firmware et du journal" width="900">

</div>

## Ce que vous pouvez faire

- **Exécuter un firmware sans l'appareil.** Déposez une compilation sur la page : l'écran, les
  boutons, le son et la console série fonctionnent comme sur la carte.
- **Le déboguer.** Pause, pas à pas, sauvegarde et restauration de l'état, console, arbre de
  l'interface, tâches et mémoire.
- **Essayer le firmware des autres.** Un `.bin` fusionné, un dossier de compilation `idf.py` ou un
  `.pebundle` s'exécutent tels quels. Rien n'est envoyé : tout reste dans votre navigateur.
- **L'automatiser.** Une ligne de commande et un serveur MCP pour les scripts, la CI et les agents
  IA.

## Démarrage rapide

Le plus simple est la [version en ligne](https://passportsim.bugs.cc) : ouvrez-la et déposez votre
firmware sur la page.

Installer la ligne de commande depuis la dernière version publiée :

```sh
curl -fsSL https://passportsim.bugs.cc/install.sh | sh      # macOS (Apple silicon), Linux
```

Sous Debian, Ubuntu et Arch Linux, chaque version publiée fournit aussi un `.deb` et un
`PKGBUILD` ; voir la [section 9 du guide de démarrage](quickstart.md#9-linux).

```powershell
irm https://passportsim.bugs.cc/install.ps1 | iex           # Windows x64 (PowerShell)
```

Pour la compiler et l'exécuter depuis les sources, il faut [Rust](https://rustup.rs), [Bun](https://bun.sh) et [just](https://github.com/casey/just)
(ou `make`).

```sh
just setup    # une seule fois
just run      # compile et ouvre l'interface web sur http://127.0.0.1:4173/
```

Autres commandes :

| Commande | Rôle |
|---|---|
| `just cli start --fw official` | Lance la ligne de commande avec des arguments |
| `just test` | Tests unitaires |
| `just package` | Construit un paquet pour cet ordinateur dans `target/package/` |
| `just deploy` | Publie l'interface web sur Cloudflare Workers |
| `just` | Liste toutes les commandes |

Avec `make`, les arguments passent par des variables : `make run PORT=8080`,
`make cli ARGS="start"`.

## Dans le navigateur

- **Le mode simple** s'ouvre en premier : l'appareil, une zone où déposer votre firmware et un
  journal.
- **Le mode avancé** ajoute le contrôle de l'exécution, la console série, l'arbre de l'interface,
  l'enregistrement des événements et des cartes pour la batterie, l'USB, l'audio, le NFC, le Wi-Fi
  et le Bluetooth.

La page existe en français, anglais, chinois et japonais, en thème clair et sombre.

<div align="center">
<img src="../../images/fr/web-advanced.png" alt="Mode avancé exécutant la démo, la console série filtrée sur les lignes du bootloader et toutes les cartes de l'appareil" width="900">
<br><sub>Le mode avancé : contrôle de l'exécution, console série (filtrée sur <code>boot</code>) et cartes batterie, USB, audio, Wi-Fi, Bluetooth, NFC et instantanés</sub>
</div>

<div align="center">
<img src="../../images/fr/web-simple-dark.png" alt="Mode simple en thème sombre, juste après le chargement du firmware Passport Keys" width="900">
<br><sub>Charger votre propre firmware (ici Passport Keys)</sub>
</div>

## En ligne de commande

```sh
just package
cd target/package/passportsim-*-macos-arm64
./passportsim start                  # démarre la démo
./passportsim start path/to/firmware.bin
./passportsim screenshot             # enregistre l'écran en PNG
./passportsim serial read            # lit la console
./passportsim stop
```

Sous Windows, l'exécutable s'appelle `passportsim.exe`. Le [guide de démarrage](quickstart.md)
décrit le premier lancement sur chaque système.

## Avec des agents IA

`passportsim mcp` est un serveur MCP. Ajoutez-le à votre client MCP :

```json
{ "mcpServers": { "passportsim": { "command": "/path/to/passportsim", "args": ["mcp"] } } }
```

L'agent peut démarrer un firmware, appuyer sur les boutons, attendre une ligne de la console, lire
l'arbre de l'interface et faire des captures d'écran. Ajoutez la
[compétence pour agents](../../../skills/passportsim/SKILL.md) avec
`npx skills add BlackHole1/passportsim`, ou copiez `skills/passportsim/` dans le dossier des
compétences de votre agent.

<div align="center">
<img src="../../images/fr/web-advanced-ui-tree.png" alt="L'onglet arbre de l'interface : l'arbre des widgets que lit un agent, le widget survolé encadré à l'écran" width="900">
<br><sub>L'arbre de l'interface que lit un agent, le widget survolé encadré à l'écran</sub>
</div>

## Systèmes pris en charge

| | |
|---|---|
| macOS sur puce Apple | Pris en charge |
| Windows 10 ou plus récent, x64 | Pris en charge |
| Linux x86_64 et aarch64 (glibc) | Pris en charge |
| Navigateurs | Chrome, Edge, Firefox et Safari |

## En savoir plus

| | |
|---|---|
| [Fonctionnement](overview.md) | Ce qui est émulé, l'architecture, le déterminisme et la fidélité |
| [Démarrage](quickstart.md) | Paquets, premier lancement, démon, bundle web, Windows et Linux |
| [Commandes](../../commands/) | Chaque commande, ses arguments et ses erreurs |
| [Déployer sur Cloudflare](deploy-cloudflare.md) | Publier l'interface web comme site statique |
| [Architecture](ARCHITECTURE.md) | La conception complète |

Les références générées (commandes, codes d'erreur, `fidelity.md`, schémas), `THIRD_PARTY.md` et
`LICENSE` n'existent qu'en anglais.

## Contribuer et licence

Les contributions sont les bienvenues : lisez [CONTRIBUTING.md](CONTRIBUTING.md) et le
[code de conduite](CODE_OF_CONDUCT.md). Signalez les problèmes de sécurité comme l'indique
[SECURITY.md](SECURITY.md).

Licence MIT, voir [LICENSE](../../../LICENSE). Les éléments tiers sont listés dans
[THIRD_PARTY.md](../../../THIRD_PARTY.md). FoloToy, AI Passport, Espressif et ESP32 sont des noms
appartenant à leurs propriétaires respectifs.
