//! 编译期契约锁（不参与运行）：把共用的线格式样本喂给前端 TS 接口。
//! `npm run check` 会在这里做结构校验 —— 后端改了字段名，样本被 Rust 侧
//! 测试逼着同步改，这里就会因为「缺字段 / 多字段」直接报错。
//! 运行时断言在同目录的 `contracts.test.ts`。

import fsEntry from '../../../contracts/fs_entry.json';
import genSettings from '../../../contracts/gen_settings.json';
import type { FsEntry, ImageGenSettings } from './api/client';

const fs: FsEntry = fsEntry;
const gen: ImageGenSettings = genSettings;

export { fs, gen };
