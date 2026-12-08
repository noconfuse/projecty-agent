// ACP 档位分类/中文映射的回归防线。`acpConfig.ts` 是三个胶囊组件共用的唯一真源，
// 改判定或词表前先跑 `npm test`。
//
// 2026-11-21 实测回归：qwen 底栏反复冒出一枚「Off / On」开关胶囊 —— 它不是思考档，
// 是 qwen 上报的一个独立开关；旧的「非 model/思考/权限 ⇒ 模式」兜底排除法挡不住它。
// 正解是三个组件都用白名单认领，未知档一律不画（权限档 id 也叫 mode，要从模式里排除）。
// 这几条把该行为钉死。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  isEffort,
  isSessionMode,
  isPermission,
  isModelChipConfig,
  EFFORT_ZH,
  modeDesc,
  modeLabel,
  type AcpConfig,
} from './acpConfig.ts';

function opt(id: string, category: string, values: string[]): AcpConfig {
  return {
    id,
    category,
    name: id,
    current: values[0] ?? '',
    options: values.map((v) => ({ value: v, name: v })),
  };
}

test('各家思考档都认得出，绝不冒成底栏的模式胶囊', () => {
  // id / category 组合取自真机：thought_level、reasoning_effort、thinking 等各家报法。
  for (const [id, category] of [
    ['reasoning_effort', 'thought_level'],
    ['thinking', 'mode'],
    ['enable_thinking', 'other'],
  ]) {
    const o = opt(id, category, ['none', 'auto']);
    assert.equal(isEffort(o), true, `${id} 必须被认成思考档`);
    assert.equal(isSessionMode(o), false, `${id} 不能在底栏出模式胶囊`);
  }
});

test('qwen 的 mode 档是审批模式，五档悬浮说明逐条照官方原文给全', () => {
  const mode = opt('mode', 'mode', ['plan', 'default', 'auto-edit', 'auto', 'yolo']);
  assert.equal(isSessionMode(mode), true, 'mode 档本身仍要出现在底栏');
  for (const c of mode.options) {
    assert.ok(modeDesc(c.value), `${c.value} 缺官方说明`);
  }
  assert.equal(modeDesc('auto-edit'), '自动批准文件编辑。');
  assert.equal(modeDesc('yolo'), '自动批准所有工具。');
  assert.equal(modeDesc('build'), '', '没有官方原文的档不编造说明');
});

test('qwen 的 auto-edit 翻成中文，不再冒出英文 Auto Edit', () => {
  // qwen 官方 value 是 auto-edit（连字符），name 是 "Auto Edit"。
  // 旧词表键写成「auto edit」查不到 ⇒ 回落显示了英文原文。
  assert.equal(modeLabel('auto-edit', 'Auto Edit'), '自动编辑');
  assert.equal(modeLabel('AUTO_EDIT', 'Auto Edit'), '自动编辑', '大小写/下划线也归一化');
  assert.equal(modeLabel('plan', 'Plan'), '计划');
  assert.equal(modeLabel('weird-value', 'Original'), 'Original', '映射不到回落原文');
});

test('qwen 上报的未知 Off/On 开关不冒进任何底栏 chip', () => {
  // qwen 的 configOptions 里除 model/mode/reasoning_effort 外还有独立开关档
  // （真机：只有 Off/On 两值）。它既不是思考档也不是权限/模式，谁都不该认领。
  const stray = opt('some-toggle', 'general', ['off', 'on']);
  assert.equal(isEffort(stray), false);
  assert.equal(isPermission(stray), false);
  assert.equal(isSessionMode(stray), false, '兜底排除法不能把未知档当模式');
  assert.equal(isModelChipConfig(stray), false, '模型胶囊也不认未知档');
});

test('底栏三组件的白名单互不重叠、各归其位', () => {
  const model = opt('model', 'model', ['a', 'b']);
  const mode = opt('mode', 'mode', ['plan', 'auto']);
  const perm = opt('mode', 'mode', ['read-only', 'agent-full-access']);
  const effort = opt('reasoning_effort', 'thought_level', ['none', 'high']);
  assert.equal(isModelChipConfig(model), true);
  assert.equal(isModelChipConfig(effort), true);
  assert.equal(isModelChipConfig(mode), false);
  assert.equal(isModelChipConfig(perm), false);
  assert.equal(isSessionMode(mode), true);
  assert.equal(isSessionMode(perm), false, '权限档不该被模式胶囊抢走');
  assert.equal(isPermission(perm), true);
});

test('qwen 关闭思考的 value=none 有中文', () => {
  assert.equal(EFFORT_ZH.none, '关闭');
});
