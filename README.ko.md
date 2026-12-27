<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>기다림 없이 빠르고 현대적인 macOS용 Finder 대안. Rust와 GPUI로 개발했습니다.</b><br>
ArkeX는 macOS에 집중하는 <a href="https://github.com/Koimsurai/Arke">Arke</a>의 독립 포크입니다.</p>

<p align="center"><strong>ArkeX는 빠르게 개발되고 있습니다. 아직 안정 버전은 제공하지 않습니다.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <b>한국어</b></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#시작하기">시작하기</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">릴리스</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">의견 보내기</a>
</p>

![사이드바, 파일 목록, 미리 보기가 있는 macOS용 ArkeX의 영어 인터페이스](.github/assets/macos/overview.png)

## macOS 주요 기능

- **현대적인 인터페이스** GPU 가속 렌더링, 테마 전환, macOS 26 이상에서 Liquid Glass 지원(WIP).
- **고성능 인덱싱** macOS와 APFS에 최적화된 인덱스로, 메타데이터 일괄 읽기와 트라이그램 파일 이름 인덱싱을 결합해 검색 속도를 높입니다.
- **파일 검색** 이름, 병음 또는 병음의 머리글자로 파일과 폴더를 찾고, ‘이 Mac’에서 전체 파일 이름 검색을 사용할 수 있습니다.
- **익숙한 조작 방식** 주소 표시줄, 파일 미리 보기, 빠른 터미널 열기, 파일 속성 설정 등 여러 데스크톱 플랫폼 사용자에게 익숙한 기능을 제공합니다.
- **내장 압축 도구** 일반적인 형식의 압축 파일을 만들고, 내용을 탐색하고, 압축을 풀 수 있습니다.
- **네트워크 연결** SFTP와 WebDAV 연결을 내장하며, 시스템에 마운트된 SMB 공유를 탐색할 수 있습니다.

## 기능

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="도구 모음의 삭제 단추를 레이아웃 편집기의 휴지통으로 끌어 놓는 모습"></picture><br><b>레이아웃 편집기</b><br>도구 모음의 단추와 사이드바의 섹션을 창에서 바로 끌어 옮기고, 쓰지 않는 것은 숨길 수 있습니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="사진 보기를 스크롤하는 모습. 옆에 월과 연도가 표시됨"></picture><br><b>사진 보기</b><br>사진을 각자의 비율대로, 잘라 내지 않고 표시하며, 옆에 월과 연도가 나타납니다.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="두 창으로 나눈 탭. 왼쪽은 자세히 보기, 오른쪽은 아이콘 보기"></picture><br><b>분할 보기</b><br>탭 하나에 두 창을 두고 동기화하여 탐색하거나 내용을 비교합니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Markdown 파일을 표시하는 빠른 미리 보기"></picture><br><b>빠른 미리 보기</b><br>Space 키로 이미지, 카메라 RAW 파일, PDF, Office, Markdown, 코드, 압축 파일, 동영상, 오디오를 미리 봅니다. <b>macOS의 오디오 및 비디오 미리 보기는 개발 중입니다(WIP).</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="macOS용 ArkeX의 컨텍스트 메뉴"><br><b>빠른 바로 가기 메뉴</b><br>ArkeX의 컨텍스트 메뉴.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="밝은 테마와 어두운 테마, 강조 색 설정"></picture><br><b>원하는 색</b><br>밝은 테마, 어두운 테마, 어두운 회색 테마, 강조 색, 배경 색조 또는 이미지.</td>
  </tr>
</table>

- **검색**: 입력하는 대로 폴더 또는 컴퓨터 전체를 검색하며, 종류, 크기, 날짜 필터와 파일 내용
  검색을 지원합니다([검색 구문](docs/search.md), 영어).
- **파일**: 일시 중지할 수 있는 작업 대기열, 실행 취소와 다시 실행, 일괄 이름 바꾸기, 파일을
  모아 두는 임시 보관함.
- **위치** 오프라인 상태를 빠르게 알리는 네트워크 공유, Android MTP 지원(**WIP**), SFTP와 WebDAV(실험적), zip, 7z, tar, RAR 압축 파일.
- **키보드와 화면 읽기 프로그램**: 모든 기능을 키보드로 사용할 수 있고, 모든 바로 가기 키를
  변경할 수 있으며([키보드 가이드](docs/keyboard.md), 영어), 화면 읽기 프로그램도 지원합니다
  (NVDA로 확인).

## 시작하기

**macOS 13.0 이상**이 필요합니다.

1. [Releases](https://github.com/wmltogether/ArkeX/releases)에서 Apple Silicon은 `macos-arm64.dmg`, Intel은 `macos-x64.dmg`로 끝나는 파일을 선택하세요.
2. 디스크 이미지를 열고 **ArkeX.app**을 **응용 프로그램**으로 드래그하세요.
3. ad hoc 서명 빌드는 처음 열 때 macOS에서 차단될 수 있습니다. 다운로드 출처를 신뢰한다면 **시스템 설정 → 개인정보 보호 및 보안**에서 ArkeX 실행을 허용하세요.

### macOS에서 첫 실행을 차단하는 경우

먼저 설치 파일을 이 저장소의 [Releases](https://github.com/wmltogether/ArkeX/releases)에서 받았는지 확인하세요. 앱을 **응용 프로그램**으로 이동한 뒤 **터미널**에서 다음 명령을 실행하면 다운로드 격리 속성을 제거하고 ArkeX를 시작할 수 있습니다.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

`xattr` 명령은 ArkeX.app과 그 내부 파일의 다운로드 격리 속성만 제거합니다. 다른 위치에 설치했다면 실제 경로로 바꾸세요. [Apple의 안내](https://support.apple.com/ko-kr/102445)에 따라 **개인정보 보호 및 보안**에서 앱을 허용할 수도 있습니다.

### 소스에서 빌드

사용 중인 Mac에 맞는 패키지가 없다면 소스에서 빌드할 수 있습니다. macOS SDK가 포함된 Xcode, CMake, Python 3, rustup을 설치한 후 다음 명령을 실행하세요.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

스크립트는 ArkeX를 빌드하고 시작합니다. 특정 폴더를 열려면 스크립트에 해당 경로를 전달하세요. 자세한 내용은 [빌드 안내](CONTRIBUTING.md#macos)를 참조하세요.

<details>
<summary><b>ArkeX 데이터 저장 위치</b></summary>

- 설정과 앱 데이터는 `~/Library/Application Support/ArkeX`에 저장됩니다.
- 캐시는 `~/Library/Caches/ArkeX`에 저장됩니다.

</details>

## 라이선스

ArkeX는 Arke의 수정 버전이며 [AGPL-3.0](LICENSE)에 따라 배포됩니다. 저작권 및 재배포 고지는 [NOTICE](NOTICE)를 참조하세요. 타사 고지와 라이선스 전문은 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)와 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)에 있습니다.

Arke를 포크해서 수정할 수 있습니다. 수정한 버전을 공개할 때는 저작권 표시를 유지하고, 수정한 버전임을
밝히고, 고유한 이름과 로고를 사용하세요. [NOTICE](NOTICE)와 [TRADEMARK.md](TRADEMARK.md)를 참고하세요.

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
