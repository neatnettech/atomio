# Changelog

## [0.3.0](https://github.com/neatnettech/atomio/compare/v0.2.0...v0.3.0) (2026-05-25)


### Features

* **atomio:** click call stack frame to jump to source line ([#65](https://github.com/neatnettech/atomio/issues/65)) ([f6eda66](https://github.com/neatnettech/atomio/commit/f6eda66f1bc9714b35a0afa1b2a0d2fdd599be3d))
* **atomio:** clipboard cut/copy/paste via cmd+x/c/v ([#11](https://github.com/neatnettech/atomio/issues/11)) ([e69b7a6](https://github.com/neatnettech/atomio/commit/e69b7a65f17b6a15299cd1801e10ee38e4c82450))
* **atomio:** command palette with fuzzy search via cmd+shift+p ([#14](https://github.com/neatnettech/atomio/issues/14)) ([62871c6](https://github.com/neatnettech/atomio/commit/62871c6ea382b6629cba7374bf895f751732916d))
* **atomio:** file open/save with native dialog via cmd+o / cmd+s ([#6](https://github.com/neatnettech/atomio/issues/6)) ([27b196d](https://github.com/neatnettech/atomio/commit/27b196d672e00b5e50568fc5c1d7a32bedbba395))
* **atomio:** render line number gutter and visible caret ([#8](https://github.com/neatnettech/atomio/issues/8)) ([c383a95](https://github.com/neatnettech/atomio/commit/c383a95ee653052f6e4d4825c95799c2b346f3a9))
* **atomio:** revert-to-saved command + cursor-stable reload ([#84](https://github.com/neatnettech/atomio/issues/84)) ([91e27e1](https://github.com/neatnettech/atomio/commit/91e27e13e47d33896f599c71480f91df68f4c652))
* **atomio:** selection-extending moves, shift/home/end/cmd+a, selection highlight ([#10](https://github.com/neatnettech/atomio/issues/10)) ([e55818b](https://github.com/neatnettech/atomio/commit/e55818b784d2e2fa208e9039c84a47faeee48c89))
* **console:** seed crate with bounded log buffer and CDP event parser ([#21](https://github.com/neatnettech/atomio/issues/21)) ([27e9703](https://github.com/neatnettech/atomio/commit/27e97032eabc57df65e6a355a60ff022114638ab))
* **debugger:** script registry + Metro source fetch + read-only buffers ([#24](https://github.com/neatnettech/atomio/issues/24)) ([806ddac](https://github.com/neatnettech/atomio/commit/806ddacb6e9406817789e31820ccd1fb6ea955ce))
* **editor_core:** add BufferSnapshot for cheap async reads ([#116](https://github.com/neatnettech/atomio/issues/116)) ([9dca29c](https://github.com/neatnettech/atomio/commit/9dca29c74f5f0bf8bd50a1d3297f4178262bb41b))
* **editor_core:** add EditorState with cursor moves, editing, undo/redo ([#7](https://github.com/neatnettech/atomio/issues/7)) ([00356ae](https://github.com/neatnettech/atomio/commit/00356aeb1c5744c8685e09a610672e885fa6e30b))
* **editor_core:** anchor type that survives edits ([#83](https://github.com/neatnettech/atomio/issues/83)) ([e2c1330](https://github.com/neatnettech/atomio/commit/e2c1330b4f5ee66b9c9ed64fe35046e9242bcd1e))
* **editor_core:** group contiguous typing into single undo steps ([#82](https://github.com/neatnettech/atomio/issues/82)) ([eb5ba36](https://github.com/neatnettech/atomio/commit/eb5ba363f2817ddae261a73c5e4dc9922ea76d47))
* **editor_core:** scaffold Cargo workspace with Buffer and Selection ([717639b](https://github.com/neatnettech/atomio/commit/717639b23980d2d7d2da360c64b058349955930e))
* **workspace:** persisted AppState + recents in palette ([#72](https://github.com/neatnettech/atomio/issues/72)) ([1ba97e8](https://github.com/neatnettech/atomio/commit/1ba97e84715ad24f2d5ae47744decf7b0570926b))


### Bug Fixes

* **release:** pin explicit versions so release-please can parse workspace ([#4](https://github.com/neatnettech/atomio/issues/4)) ([2b79fc0](https://github.com/neatnettech/atomio/commit/2b79fc0aaa4bce0f7b6e995c261b406a0353a6a9))
