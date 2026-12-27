<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>Eine schnelle, moderne Finder-Alternative für macOS, die Sie nicht warten lässt. Entwickelt mit Rust und GPUI.</b><br>
ArkeX ist ein eigenständiger, auf macOS ausgerichteter Fork von <a href="https://github.com/Koimsurai/Arke">Arke</a>.</p>

<p align="center"><strong>ArkeX wird schnell weiterentwickelt. Eine stabile Version ist derzeit noch nicht verfügbar.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <b>Deutsch</b> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#erste-schritte">Erste Schritte</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Veröffentlichungen</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Feedback</a>
</p>

![ArkeX unter macOS mit englischer Oberfläche, Seitenleiste, Dateiliste und Vorschau](.github/assets/macos/overview.png)

## macOS im Überblick

- **Moderne Oberfläche** GPU-beschleunigte Darstellung, wechselbare Themes und Liquid Glass unter macOS 26 und neuer (WIP).
- **Schnelle Indizierung** Für macOS und APFS optimierter Index mit gebündeltem Lesen von Metadaten und Trigramm-Indizierung für schnelle Dateinamensuchen.
- **Dateisuche** Dateien und Ordner nach Namen, Pinyin oder Initialen finden und mit „Dieser Mac“ global nach Dateinamen suchen.
- **Vertraute Bedienung** Adressleiste, Dateivorschau, schneller Terminalzugriff und Dateieigenschaften mit plattformübergreifend vertrauten Bedienelementen.
- **Integrierte Archivwerkzeuge** Archive in gängigen Formaten erstellen, durchsuchen und entpacken.
- **Netzwerkverbindungen** Integrierte SFTP- und WebDAV-Verbindungen sowie Zugriff auf vom System eingebundene SMB-Freigaben.

## Funktionen

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Die Schaltfläche „Löschen“ wird aus der Symbolleiste in den Papierkorb des Layout-Editors gezogen"></picture><br><b>Layout-Editor</b><br>Ziehen Sie die Schaltflächen der Symbolleiste und die Bereiche der Seitenleiste direkt im Fenster an ihren Platz und blenden Sie aus, was Sie nicht brauchen.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Scrollen durch die Ansicht „Fotos“, daneben die Monate und Jahre"></picture><br><b>Ansicht „Fotos“</b><br>Bilder in ihrem eigenen Seitenverhältnis, keines beschnitten, mit den Monaten und Jahren daneben.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Eine in zwei Bereiche geteilte Registerkarte, links Details, rechts Symbole"></picture><br><b>Geteilte Ansicht</b><br>Zwei Bereiche in einer Registerkarte, die synchron navigieren oder ihren Inhalt vergleichen.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Die Schnellansicht zeigt eine Markdown-Datei"></picture><br><b>Schnellansicht</b><br>Die Leertaste zeigt eine Vorschau von Bildern, Kamera-Rohdateien, PDF, Office, Markdown, Code, Archiven, Videos und Audio. <b>Audio- und Videovorschau unter macOS ist WIP.</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="Kontextmenü von ArkeX unter macOS"><br><b>Ein schnelles Kontextmenü</b><br>Das Kontextmenü von ArkeX.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Einstellungen für Design und Akzentfarbe, hell und dunkel"></picture><br><b>Ihre Farben</b><br>Helles, dunkles und dunkelgraues Design, Akzentfarben sowie eine Hintergrundtönung oder ein Hintergrundbild.</td>
  </tr>
</table>

- **Suche**: schon während der Eingabe, in einem Ordner oder auf dem ganzen Computer, mit Filtern für
  Typ, Größe und Datum und auch in Dateien ([Suchsyntax](docs/search.md), auf Englisch).
- **Dateien**: eine Warteschlange, die sich anhalten lässt, Rückgängig und Wiederholen, Stapelumbenennung
  und eine Ablage zum Sammeln von Dateien.
- **Orte** Netzwerkfreigaben mit schneller Fehlermeldung bei Nichterreichbarkeit, Android-MTP-Unterstützung (**WIP**), SFTP und WebDAV (experimentell) sowie zip-, 7z-, tar- und RAR-Archive.
- **Tastatur und Screenreader**: alles ist per Tastatur erreichbar, jede Tastenkombination lässt sich
  ändern ([Tastaturanleitung](docs/keyboard.md), auf Englisch), und es funktioniert mit Screenreadern
  (mit NVDA geprüft).

## Erste Schritte

Erfordert **macOS 13.0 oder neuer**.

1. Wählen Sie unter [Releases](https://github.com/wmltogether/ArkeX/releases) die Datei mit der Endung `macos-arm64.dmg` für Apple Silicon oder `macos-x64.dmg` für Intel.
2. Öffnen Sie das Image und ziehen Sie **ArkeX.app** in den Ordner **Programme**.
3. macOS kann einen ad hoc signierten Build beim ersten Start blockieren. Wenn Sie der Downloadquelle vertrauen, erlauben Sie das Öffnen unter **Systemeinstellungen → Datenschutz & Sicherheit**.

### Wenn macOS den ersten Start blockiert

Prüfen Sie zunächst, dass die Installationsdatei aus den [Releases dieses Repositorys](https://github.com/wmltogether/ArkeX/releases) stammt. Nachdem Sie die App in **Programme** verschoben haben, öffnen Sie **Terminal** und führen Sie die folgenden Befehle aus, um die Download-Quarantänemarkierung zu entfernen und ArkeX zu starten.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

Der Befehl `xattr` entfernt nur das Download-Quarantäneattribut von ArkeX.app und dessen Inhalt. Bei einem anderen Installationsort passen Sie den Pfad an. Sie können die App auch gemäß [Apples Anleitung](https://support.apple.com/de-de/102445) unter **Datenschutz & Sicherheit** zulassen.

### Aus dem Quellcode bauen

Falls kein passendes Paket verfügbar ist, können Sie ArkeX selbst bauen. Installieren Sie Xcode mit dem macOS SDK, CMake, Python 3 und rustup und führen Sie dann die folgenden Befehle aus.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

Das Skript baut und startet ArkeX. Übergeben Sie einen Ordnerpfad, um diesen zu öffnen. Einzelheiten stehen in der [Build-Anleitung](CONTRIBUTING.md#macos).

<details>
<summary><b>Wo speichert ArkeX seine Daten?</b></summary>

- Einstellungen und Anwendungsdaten liegen unter `~/Library/Application Support/ArkeX`.
- Der Cache liegt unter `~/Library/Caches/ArkeX`.

</details>

## Lizenz

ArkeX ist eine veränderte Version von Arke unter der [AGPL-3.0](LICENSE). Urheberrechts- und Weiterverteilungshinweise stehen in [NOTICE](NOTICE). Hinweise zu Drittanbietern und deren Lizenztexte finden Sie in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) und [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Sie können Arke forken und ändern. Wenn Sie eine geänderte Version veröffentlichen, behalten Sie den
Copyright-Hinweis bei, kennzeichnen Sie sie als geändert und geben Sie ihr einen eigenen Namen und ein
eigenes Logo: siehe [NOTICE](NOTICE) und [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
