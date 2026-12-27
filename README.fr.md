<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>Une alternative à Finder rapide et moderne pour macOS, qui ne vous fait pas attendre. Développée avec Rust et GPUI.</b><br>
ArkeX est un fork indépendant d’<a href="https://github.com/Koimsurai/Arke">Arke</a>, consacré à macOS.</p>

<p align="center"><strong>ArkeX évolue rapidement. Aucune version stable n’est encore disponible.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <b>Français</b> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#prise-en-main">Prise en main</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Versions</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Vos retours</a>
</p>

![ArkeX sous macOS en anglais, avec barre latérale, liste de fichiers et aperçu](.github/assets/macos/overview.png)

## Fonctions pour macOS

- **Interface moderne** Rendu accéléré par le GPU, choix de thèmes et Liquid Glass sous macOS 26 et versions ultérieures (WIP).
- **Indexation performante** Un index optimisé pour macOS et APFS, associant lecture des métadonnées par lots et indexation des noms par trigrammes pour accélérer les recherches.
- **Recherche de fichiers** Retrouvez fichiers et dossiers par nom, pinyin ou initiales, et recherchez les noms de fichiers dans « Ce Mac ».
- **Commandes familières** Barre d’adresse, aperçus, accès rapide au terminal et propriétés des fichiers, avec des commandes familières aux utilisateurs de plusieurs plateformes.
- **Outils d’archivage intégrés** Créez, parcourez et extrayez des archives dans les formats courants.
- **Connexions réseau** Connexions SFTP et WebDAV intégrées et navigation dans les partages SMB montés par le système.

## Fonctionnalités

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Le bouton Supprimer de la barre d'outils est glissé dans la corbeille de l'éditeur de disposition"></picture><br><b>Éditeur de disposition</b><br>Faites glisser les boutons de la barre d'outils et les sections de la barre latérale directement dans la fenêtre, et masquez ce que vous n'utilisez pas.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Défilement dans l'affichage Photos, avec les mois et les années à côté"></picture><br><b>Affichage Photos</b><br>Les images gardent leur propre format, aucune n'est recadrée, avec les mois et les années à côté.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Un onglet divisé en deux volets, détails à gauche et icônes à droite"></picture><br><b>Affichage divisé</b><br>Deux volets dans un onglet qui naviguent de façon synchronisée ou comparent leur contenu.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="L'aperçu rapide affichant un fichier Markdown"></picture><br><b>Aperçu rapide</b><br>La barre d'espace affiche un aperçu des images, des fichiers raw d'appareils photo, des PDF, des fichiers Office, du Markdown, du code, des archives, des vidéos et de l'audio. <b>L’aperçu audio et vidéo sous macOS est en cours de développement (WIP).</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="Menu contextuel d’ArkeX sous macOS"><br><b>Un menu contextuel rapide</b><br>Le menu contextuel d’ArkeX.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Paramètres du thème et de la couleur d'accentuation, clair et sombre"></picture><br><b>Vos couleurs</b><br>Thèmes clair, sombre et gris foncé, couleurs d'accentuation, et une teinte ou une image d'arrière-plan.</td>
  </tr>
</table>

- **Recherche** : pendant la saisie, dans un dossier ou sur tout l'ordinateur, avec des filtres de
  type, de taille et de date, et aussi dans les fichiers ([syntaxe de recherche](docs/search.md), en
  anglais).
- **Fichiers** : une file d'attente que vous pouvez suspendre, annuler et rétablir, le renommage par
  lots, et une étagère pour rassembler des fichiers.
- **Emplacements** Partages réseau signalant rapidement une indisponibilité, prise en charge d’Android MTP (**WIP**), SFTP et WebDAV (expérimental), et archives zip, 7z, tar et RAR.
- **Clavier et lecteurs d'écran** : tout est accessible au clavier, chaque raccourci peut être modifié
  ([guide du clavier](docs/keyboard.md), en anglais), et Arke fonctionne avec les lecteurs d'écran
  (vérifié avec NVDA).

## Prise en main

Nécessite **macOS 13.0 ou une version ultérieure**.

1. Dans les [Releases](https://github.com/wmltogether/ArkeX/releases), choisissez le fichier se terminant par `macos-arm64.dmg` pour Apple Silicon ou `macos-x64.dmg` pour Intel.
2. Ouvrez l’image disque et faites glisser **ArkeX.app** dans **Applications**.
3. macOS peut bloquer une version signée ad hoc au premier lancement. Si vous faites confiance à la source, autorisez ArkeX dans **Réglages Système → Confidentialité et sécurité**.

### Si macOS bloque le premier lancement

Vérifiez d’abord que le programme d’installation provient des [Releases de ce dépôt](https://github.com/wmltogether/ArkeX/releases). Après avoir déplacé l’app dans **Applications**, ouvrez **Terminal** et exécutez les commandes suivantes pour supprimer l’attribut de quarantaine du téléchargement et lancer ArkeX.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

La commande `xattr` supprime uniquement l’attribut de quarantaine d’ArkeX.app et de son contenu. Si l’app est installée ailleurs, adaptez le chemin. Vous pouvez également suivre les [instructions d’Apple](https://support.apple.com/fr-fr/102445) pour l’autoriser dans **Confidentialité et sécurité**.

### Compiler depuis les sources

Si aucun paquet ne convient à votre Mac, vous pouvez compiler ArkeX. Installez Xcode avec le SDK macOS, CMake, Python 3 et rustup, puis exécutez les commandes suivantes.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

Le script compile et lance ArkeX. Pour ouvrir un dossier précis, passez son chemin au script. Consultez les [instructions de compilation](CONTRIBUTING.md#macos).

<details>
<summary><b>Où ArkeX conserve-t-il ses données ?</b></summary>

- Les réglages et données de l’app sont dans `~/Library/Application Support/ArkeX`.
- Le cache est dans `~/Library/Caches/ArkeX`.

</details>

## Licence

ArkeX est une version modifiée d’Arke distribuée sous [AGPL-3.0](LICENSE). Les mentions de droits d’auteur et de redistribution figurent dans [NOTICE](NOTICE). Les mentions et licences des tiers se trouvent dans [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) et [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Vous pouvez forker et modifier Arke. Si vous publiez une version modifiée, conservez la mention de
copyright, indiquez qu'elle est modifiée et donnez-lui un nom et un logo qui lui sont propres : voir
[NOTICE](NOTICE) et [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
