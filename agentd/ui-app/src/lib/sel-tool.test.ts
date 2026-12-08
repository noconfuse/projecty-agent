// 选区浮标「点外面就收」的回归防线。
//
// 浮标(pick) 和浏览器选区是两个源：选区被清而浮标没收到 ⇒「选中丢了浮标还在」；
// WebKit 残留旧选区 ⇒ mouseup 把浮标重新定位到点击点（中栏会话 / 右栏面板实测）。
// 守卫捕获阶段见 mousedown 就问 shouldDismissSel，收的时候连选区一起清。
// 最关键的一条边界：**点在浮标自己身上不能收** —— 否则按钮还没 click 浮标先没了。

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { shouldDismissSel } from './sel-tool.ts';

/// 最小 target 桩：只实现 closest（守卫只用这一个方法）。
function target(closestToSelTool: boolean | null): EventTarget | null {
  if (closestToSelTool === null) return null;
  return {
    closest(sel: string) {
      return sel === '.sel-tool' && closestToSelTool ? ({}) : null;
    }
  } as unknown as EventTarget;
}

test('点在浮标按钮上：不收（按钮点击不能被误伤）', () => {
  assert.equal(shouldDismissSel(target(true)), false);
});

test('点在浮标外：收（这是错位/残留的修复路径）', () => {
  assert.equal(shouldDismissSel(target(false)), true);
});

test('没有 closest 的 target / null：按安全侧收起', () => {
  assert.equal(shouldDismissSel(target(null)), true);
  assert.equal(shouldDismissSel({} as EventTarget), true);
});
