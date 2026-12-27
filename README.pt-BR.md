<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>Uma alternativa ao Finder rápida e moderna para macOS, que não faz você esperar. Desenvolvida com Rust e GPUI.</b><br>
ArkeX é um fork independente do <a href="https://github.com/Koimsurai/Arke">Arke</a> voltado ao macOS.</p>

<p align="center"><strong>ArkeX está evoluindo rapidamente. Ainda não há uma versão estável disponível.</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <b>Português (Brasil)</b> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#primeiros-passos">Primeiros passos</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Versões</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Feedback</a>
</p>

![ArkeX no macOS em inglês, com barra lateral, lista de arquivos e painel de prévia](.github/assets/macos/overview.png)

## Destaques do macOS

- **Interface moderna** Renderização acelerada por GPU, troca de temas e Liquid Glass no macOS 26 ou posterior (WIP).
- **Indexação de alto desempenho** Índice otimizado para macOS e APFS, combinando leitura de metadados em lote e indexação de nomes por trigramas para acelerar as buscas.
- **Busca de arquivos** Encontre arquivos e pastas por nome, pinyin ou iniciais e use “Este Mac” para buscar nomes de arquivos globalmente.
- **Controles familiares** Barra de endereços, prévias de arquivos, acesso rápido ao terminal e propriedades dos arquivos, com controles familiares a usuários de diferentes plataformas.
- **Ferramentas de compactação integradas** Crie, explore e extraia arquivos compactados em formatos comuns.
- **Conexões de rede** Conexões SFTP e WebDAV integradas e navegação em compartilhamentos SMB montados pelo sistema.

## Recursos

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Arrastando o botão Excluir da barra de ferramentas para a lixeira do editor de layout"></picture><br><b>Editor de layout</b><br>Arraste os botões da barra de ferramentas e as seções da barra lateral direto na janela, e oculte o que você não usa.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Rolando pela exibição de fotos, com os meses e os anos ao lado"></picture><br><b>Exibição de fotos</b><br>Imagens no formato original, sem cortes, com os meses e os anos ao lado.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Uma guia dividida em dois painéis, detalhes à esquerda e ícones à direita"></picture><br><b>Exibição dividida</b><br>Dois painéis em uma guia que navegam em sincronia ou comparam seus conteúdos.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Visualização rápida exibindo um arquivo Markdown"></picture><br><b>Visualização rápida</b><br>O Espaço mostra uma prévia de imagens, arquivos raw de câmera, PDF, Office, Markdown, código, arquivos compactados, vídeos e áudio. <b>A prévia de áudio e vídeo no macOS está em desenvolvimento (WIP).</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="Menu de contexto do ArkeX no macOS"><br><b>Um menu de contexto rápido</b><br>O menu de contexto do ArkeX.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Configurações de tema e cor de destaque, claro e escuro"></picture><br><b>Suas cores</b><br>Temas claro, escuro e cinza escuro, cores de destaque e um matiz ou imagem de fundo.</td>
  </tr>
</table>

- **Pesquisa**: enquanto você digita, em uma pasta ou em todo o computador, com filtros de tipo,
  tamanho e data, e dentro de arquivos ([sintaxe de pesquisa](docs/search.md), em inglês).
- **Arquivos**: uma fila que você pode pausar, desfazer e refazer, renomeação em lote e uma
  prateleira para reunir arquivos.
- **Locais** Compartilhamentos de rede que informam rapidamente quando estão offline, suporte a Android MTP (**WIP**), SFTP e WebDAV (experimental), além de arquivos zip, 7z, tar e RAR.
- **Teclado e leitores de tela**: tudo pode ser alcançado pelo teclado, todos os atalhos podem ser
  alterados ([guia de teclado](docs/keyboard.md), em inglês) e funciona com leitores de tela
  (verificado com o NVDA).

## Primeiros passos

Requer **macOS 13.0 ou posterior**.

1. Em [Releases](https://github.com/wmltogether/ArkeX/releases), escolha o arquivo terminado em `macos-arm64.dmg` para Apple Silicon ou `macos-x64.dmg` para Intel.
2. Abra a imagem de disco e arraste **ArkeX.app** para **Aplicativos**.
3. O macOS pode bloquear uma compilação com assinatura ad hoc na primeira abertura. Se você confia na origem do download, permita abrir o ArkeX em **Ajustes do Sistema → Privacidade e Segurança**.

### Se o macOS bloquear a primeira abertura

Primeiro, confirme que o instalador veio das [Releases deste repositório](https://github.com/wmltogether/ArkeX/releases). Depois de mover o app para **Aplicativos**, abra o **Terminal** e execute os comandos abaixo para remover o atributo de quarentena do download e iniciar o ArkeX.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

O comando `xattr` remove apenas o atributo de quarentena de ArkeX.app e de seu conteúdo. Se você instalou o app em outro local, use o caminho correspondente. Também é possível seguir as [instruções da Apple](https://support.apple.com/pt-br/102445) para permitir o app em **Privacidade e Segurança**.

### Compilar a partir do código-fonte

Se não houver um pacote adequado ao seu Mac, você pode compilar o ArkeX. Instale Xcode com o SDK do macOS, CMake, Python 3 e rustup e execute os comandos abaixo.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

O script compila e inicia o ArkeX. Para abrir uma pasta específica, passe o caminho dela ao script. Veja as [instruções de compilação](CONTRIBUTING.md#macos).

<details>
<summary><b>Onde o ArkeX armazena os dados?</b></summary>

- As configurações e os dados do app ficam em `~/Library/Application Support/ArkeX`.
- O cache fica em `~/Library/Caches/ArkeX`.

</details>

## Licença

ArkeX é uma versão modificada do Arke, distribuída sob a [AGPL-3.0](LICENSE). Os avisos de direitos autorais e redistribuição estão em [NOTICE](NOTICE). Os avisos de terceiros e os textos das licenças estão em [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) e [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Você pode fazer um fork do Arke e modificá-lo. Se publicar uma versão modificada, mantenha o aviso de
copyright, diga que ela foi modificada e dê a ela nome e logotipo próprios: veja [NOTICE](NOTICE) e
[TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
