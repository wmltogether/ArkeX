<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>Una alternativa a Finder rápida y moderna para macOS, que no le hace esperar. Desarrollada con Rust y GPUI.</b><br>
ArkeX es una bifurcación independiente de <a href="https://github.com/Koimsurai/Arke">Arke</a> centrada en macOS.</p>

<p align="center"><strong>ArkeX evoluciona rápidamente. Todavía no hay una versión estable.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <b>Español</b> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#primeros-pasos">Primeros pasos</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Versiones</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Comentarios</a>
</p>

![ArkeX en macOS con interfaz en inglés, barra lateral, lista de archivos y vista previa](.github/assets/macos/overview.png)

## Características de macOS

- **Interfaz moderna** Renderizado acelerado por GPU, cambio de temas y Liquid Glass en macOS 26 y posteriores (WIP).
- **Indexación de alto rendimiento** Índice optimizado para macOS y APFS, con lectura de metadatos por lotes e indexación de nombres mediante trigramas para agilizar las búsquedas.
- **Búsqueda de archivos** Encuentre archivos y carpetas por nombre, pinyin o iniciales, y use «Este Mac» para buscar nombres de archivo de forma global.
- **Controles familiares** Barra de direcciones, vistas previas, acceso rápido al terminal y propiedades de archivos, con controles familiares para usuarios de distintas plataformas.
- **Herramientas de compresión integradas** Cree, explore y extraiga archivos comprimidos en formatos habituales.
- **Conexiones de red** Conexiones SFTP y WebDAV integradas y acceso a recursos SMB montados por el sistema.

## Características

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Arrastrando el botón Eliminar de la barra de herramientas a la papelera del editor de diseño"></picture><br><b>Editor de diseño</b><br>Arrastre los botones de la barra de herramientas y las secciones de la barra lateral directamente en la ventana, y oculte lo que no use.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Desplazándose por la vista Fotos, con los meses y los años al lado"></picture><br><b>Vista Fotos</b><br>Las imágenes con su propia forma, sin recortar, y con los meses y los años al lado.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Una pestaña dividida en dos paneles, detalles a la izquierda e iconos a la derecha"></picture><br><b>Vista dividida</b><br>Dos paneles en una pestaña que navegan sincronizados o comparan su contenido.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="La vista rápida mostrando un archivo Markdown"></picture><br><b>Vista rápida</b><br>Con la barra espaciadora se ve una vista previa de imágenes, archivos raw de cámara, PDF, Office, Markdown, código, archivos comprimidos, vídeos y audio. <b>La vista previa de audio y vídeo en macOS está en desarrollo (WIP).</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="Menú contextual de ArkeX en macOS"><br><b>Un menú contextual rápido</b><br>El menú contextual de ArkeX.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Configuración del tema y del color de énfasis, claro y oscuro"></picture><br><b>Sus colores</b><br>Temas claro, oscuro y gris oscuro, colores de énfasis y un tinte o una imagen de fondo.</td>
  </tr>
</table>

- **Búsqueda**: mientras escribe, en una carpeta o en todo el equipo, con filtros por tipo, tamaño y
  fecha, y dentro de los archivos ([sintaxis de búsqueda](docs/search.md), en inglés).
- **Archivos**: una cola que se puede pausar, deshacer y rehacer, cambio de nombre por lotes y una
  bandeja para reunir archivos.
- **Lugares** Recursos de red que informan rápidamente si están desconectados, compatibilidad con Android MTP (**WIP**), SFTP y WebDAV (experimental), y archivos zip, 7z, tar y RAR.
- **Teclado y lectores de pantalla**: se puede llegar a todo con el teclado, todos los atajos se
  pueden cambiar ([guía de teclado](docs/keyboard.md), en inglés) y funciona con lectores de pantalla
  (comprobado con NVDA).

## Primeros pasos

Requiere **macOS 13.0 o posterior**.

1. En [Releases](https://github.com/wmltogether/ArkeX/releases), elija el archivo que termine en `macos-arm64.dmg` para Apple Silicon o en `macos-x64.dmg` para Intel.
2. Abra la imagen de disco y arrastre **ArkeX.app** a **Aplicaciones**.
3. macOS puede bloquear una compilación con firma ad hoc la primera vez que se abre. Si confía en el origen de la descarga, permita abrir ArkeX en **Ajustes del Sistema → Privacidad y seguridad**.

### Si macOS bloquea el primer inicio

Confirme primero que el instalador procede de los [Releases de este repositorio](https://github.com/wmltogether/ArkeX/releases). Tras mover la app a **Aplicaciones**, abra **Terminal** y ejecute los siguientes comandos para quitar la marca de cuarentena de la descarga e iniciar ArkeX.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

El comando `xattr` elimina únicamente el atributo de cuarentena de ArkeX.app y de su contenido. Si instaló la app en otro lugar, utilice su ruta real. También puede seguir las [instrucciones de Apple](https://support.apple.com/es-es/102445) para permitir la app en **Privacidad y seguridad**.

### Compilar desde el código fuente

Si no hay un paquete adecuado para su Mac, puede compilar ArkeX. Instale Xcode con el SDK de macOS, CMake, Python 3 y rustup y ejecute los siguientes comandos.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

El script compila e inicia ArkeX. Para abrir una carpeta concreta, pase su ruta al script. Consulte las [instrucciones de compilación](CONTRIBUTING.md#macos).

<details>
<summary><b>¿Dónde guarda ArkeX sus datos?</b></summary>

- Los ajustes y los datos de la app están en `~/Library/Application Support/ArkeX`.
- La caché está en `~/Library/Caches/ArkeX`.

</details>

## Licencia

ArkeX es una versión modificada de Arke distribuida bajo la licencia [AGPL-3.0](LICENSE). Los avisos de derechos de autor y redistribución están en [NOTICE](NOTICE). Los avisos de terceros y sus licencias se encuentran en [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) y [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Puede hacer un fork de Arke y modificarlo. Si publica una versión modificada, conserve el aviso de
copyright, indique que está modificada y dele un nombre y un logotipo propios: consulte
[NOTICE](NOTICE) y [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
