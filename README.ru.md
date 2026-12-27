<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>Быстрая и современная альтернатива Finder для macOS, которая не заставляет ждать. Создана на Rust и GPUI.</b><br>
ArkeX — независимый форк <a href="https://github.com/Koimsurai/Arke">Arke</a>, ориентированный на macOS.</p>

<p align="center"><strong>ArkeX активно развивается. Стабильная версия пока недоступна.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <b>Русский</b> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#начало-работы">Начало работы</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Выпуски</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Обратная связь</a>
</p>

![ArkeX в macOS с английским интерфейсом, боковой панелью, списком файлов и предпросмотром](.github/assets/macos/overview.png)

## Возможности для macOS

- **Современный интерфейс** Отрисовка с ускорением GPU, переключение тем и Liquid Glass в macOS 26 и новее (WIP).
- **Быстрая индексация** Индекс оптимизирован для macOS и APFS. Пакетное чтение метаданных и триграммный индекс имён ускоряют поиск файлов.
- **Поиск файлов** Ищите файлы и папки по имени, пиньиню или инициалам и используйте «Этот Mac» для глобального поиска по именам файлов.
- **Привычное управление** Адресная строка, предпросмотр файлов, быстрый запуск терминала и свойства файлов с привычными для разных настольных платформ элементами управления.
- **Встроенная работа с архивами** Создавайте, просматривайте и распаковывайте архивы распространённых форматов.
- **Сетевые подключения** Встроенные подключения SFTP и WebDAV, а также просмотр общих папок SMB, подключённых системой.

## Возможности

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Кнопка «Удалить» перетаскивается с панели инструментов в корзину редактора макета"></picture><br><b>Редактор макета</b><br>Перетаскивайте кнопки панели инструментов и разделы боковой панели прямо в окне, а то, чем не пользуетесь, скрывайте.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Прокрутка вида «Фото», рядом месяцы и годы"></picture><br><b>Вид «Фото»</b><br>Изображения в их собственных пропорциях, без обрезки, рядом месяцы и годы.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Вкладка, разделенная на две панели: слева таблица, справа значки"></picture><br><b>Две панели</b><br>Две панели во вкладке, которые синхронно перемещаются или сравнивают содержимое.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Быстрый просмотр показывает файл Markdown"></picture><br><b>Быстрый просмотр</b><br>Пробел показывает изображения, файлы RAW с камер, PDF, Office, Markdown, код, архивы, видео и аудио. <b>Предпросмотр аудио и видео в macOS находится в разработке (WIP).</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="Контекстное меню ArkeX в macOS"><br><b>Быстрое контекстное меню</b><br>Контекстное меню ArkeX.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Параметры темы и цвета выделения, светлая и темная"></picture><br><b>Ваши цвета</b><br>Светлая, темная и темно-серая темы, цвета выделения, а также оттенок или изображение фона.</td>
  </tr>
</table>

- **Поиск**: прямо по мере ввода, в папке или на всем компьютере, с фильтрами по типу, размеру и
  дате и поиском внутри файлов ([синтаксис поиска](docs/search.md), на английском).
- **Файлы**: очередь, которую можно приостановить, отмена и повтор действий, пакетное
  переименование и полка для сбора файлов.
- **Расположения** Сетевые папки с быстрым уведомлением о недоступности, поддержка Android MTP (**WIP**), SFTP и WebDAV (экспериментально), а также архивы zip, 7z, tar и RAR.
- **Клавиатура и средства чтения с экрана**: все доступно с клавиатуры, любое сочетание клавиш можно
  изменить ([руководство по клавиатуре](docs/keyboard.md), на английском), а со средствами чтения с
  экрана Arke работает (проверено с NVDA).

## Начало работы

Требуется **macOS 13.0 или новее**.

1. На странице [Releases](https://github.com/wmltogether/ArkeX/releases) выберите файл с окончанием `macos-arm64.dmg` для Apple Silicon или `macos-x64.dmg` для Intel.
2. Откройте образ диска и перетащите **ArkeX.app** в **Программы**.
3. При первом запуске macOS может заблокировать сборку с подписью ad hoc. Если вы доверяете источнику загрузки, разрешите открытие ArkeX в **Системные настройки → Конфиденциальность и безопасность**.

### Если macOS блокирует первый запуск

Сначала убедитесь, что установочный файл получен из [Releases этого репозитория](https://github.com/wmltogether/ArkeX/releases). Переместите приложение в **Программы**, откройте **Терминал** и выполните команды ниже, чтобы удалить атрибут карантина загрузки и запустить ArkeX.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

Команда `xattr` удаляет только атрибут карантина загрузки у ArkeX.app и его содержимого. Если приложение установлено в другом месте, укажите фактический путь. Также можно разрешить приложение в разделе **Конфиденциальность и безопасность** по [инструкции Apple](https://support.apple.com/ru-ru/102445).

### Сборка из исходного кода

Если подходящего пакета для вашего Mac нет, ArkeX можно собрать из исходного кода. Установите Xcode с macOS SDK, CMake, Python 3 и rustup, затем выполните следующие команды.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

Скрипт собирает и запускает ArkeX. Чтобы открыть конкретную папку, передайте её путь скрипту. Подробнее в [инструкции по сборке](CONTRIBUTING.md#macos).

<details>
<summary><b>Где ArkeX хранит данные?</b></summary>

- Настройки и данные приложения находятся в `~/Library/Application Support/ArkeX`.
- Кэш находится в `~/Library/Caches/ArkeX`.

</details>

## Лицензия

ArkeX — изменённая версия Arke, распространяемая по [AGPL-3.0](LICENSE). Уведомления об авторских правах и распространении приведены в [NOTICE](NOTICE). Уведомления и полные тексты лицензий сторонних компонентов находятся в [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) и [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Вы можете сделать форк Arke и изменить его. Если вы публикуете измененную версию, сохраните
уведомление об авторских правах, укажите, что она изменена, и дайте ей собственные название и логотип:
см. [NOTICE](NOTICE) и [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
