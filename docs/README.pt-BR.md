# Tagex

[English](../README.md) | **Português (Brasil)**

Um explorador de arquivos nativo e rápido para Windows que **não tem pastas, só tags**.

Aponte o Tagex para quantos locais quiser (pastas locais, drives ou compartilhamentos de rede SMB).
Ele indexa todos os arquivos em uma única biblioteca plana, e a partir daí você encontra as coisas combinando
tags, tipos de arquivo e busca, sem precisar lembrar em qual pasta algo está.

## Recursos

- **Tags no lugar de pastas**: clique nas tags para combiná-las (E), Alt+clique para excluir,
  "Sem tag" para achar o que ainda falta organizar.
- **Marcação rápida**: aperte `1`–`9` para alternar uma tag na seleção, arraste arquivos sobre uma tag
  ou digite o nome de uma tag no painel lateral (Enter a cria se não existir).
- **Busca**: palavras casam com nomes de arquivo, `#palavra` casa com nomes de tag (`praia #2024 #fav`).
- **SMB / compartilhamentos de rede**: adicione `\server\share` com credenciais opcionais (ou seu login do
  Windows), navegue pelos compartilhamentos de um servidor, reconecte locais offline. O índice continua
  navegável enquanto um compartilhamento está offline.
- **Miniaturas e ícones nativos** do shell do Windows (fotos, vídeos, PDFs, Office…),
  em cache no disco, então pastas de rede carregam instantaneamente na segunda vez.
- **As tags sobrevivem a movimentações e renomeações**: quando um arquivo com tags some e um arquivo idêntico
  (mesmo nome, tamanho e data) aparece em outro lugar, as tags o acompanham.
- **Inglês e português**: segue o idioma de exibição do Windows (português se o Windows estiver em português,
  inglês nos outros casos); mude quando quiser no menu de configurações ⚙.
- Visualização em grade e em lista, ordenação, seleção múltipla (Ctrl/Shift), renomear, mover para a Lixeira,
  mostrar no Explorer, copiar caminho.

## Por que Rust

Mesma velocidade de C/C++ (sem garbage collector, sem runtime), mas com segurança de memória. A interface é
[egui](https://github.com/emilk/egui) renderizada na GPU, então rolar por centenas de milhares de arquivos
continua fluido: só as linhas visíveis são montadas, e toda a biblioteca fica na memória, com as tags como
listas ordenadas de ids.

O indexador percorre os diretórios com um pool de threads (24 para compartilhamentos de rede) e pega
tamanho/data direto do `FindNextFileW`, então nunca abre arquivos individuais.

## Build

Requer Rust (stable, toolchain MSVC) no Windows 10/11.

```sh
cargo build --release
target/release/tagex.exe
```

## Atalhos

| Tecla | Ação |
| --- | --- |
| `1`–`9` | Alterna a n-ésima tag na seleção |
| `Ctrl+F` | Buscar |
| `Ctrl+A` / `Esc` | Selecionar tudo / limpar seleção |
| `Enter` | Abrir |
| `F2` | Renomear |
| `Del` | Mover para a Lixeira |
| Alt+clique em uma tag | Ocultar arquivos com essa tag |

## Dados

A biblioteca fica em `%APPDATA%\Tagex\data\library.db` (SQLite) e as miniaturas em
`%LOCALAPPDATA%\Tagex\cache\thumbs`. Defina `TAGEX_DATA` para usar outra pasta de biblioteca.
Remover um local apenas esquece seus arquivos; nada é apagado do disco, exceto por meio de
"Mover para a Lixeira".

## Estrutura

| Arquivo | O que é |
| --- | --- |
| `src/app.rs` | Janela, filtros, seleção, diálogos |
| `src/db.rs` | Schema e consultas do SQLite |
| `src/scanner.rs` | Indexador paralelo |
| `src/thumbs.rs` | Miniaturas/ícones do shell + cache em disco |
| `src/smb.rs` | Conexão SMB e listagem de compartilhamentos (WNet / NetApi) |
| `src/i18n.rs` | Textos em inglês/português e detecção de idioma |
| `src/model.rs`, `src/theme.rs` | Tipos de dados, aparência |
