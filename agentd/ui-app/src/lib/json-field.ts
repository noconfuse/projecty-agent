/** 从截断过的 JSON **预览串**里取某个字符串字段。
 *
 *  ⚠️ 参数/结果被截断时整串都 `JSON.parse` 不了：这里按 `"key":"…"` 正则在原文里抓，
 *     抓不到闭合引号也认（值到串尾为止）。值里的转义序列再用 `JSON.parse` 还原一次。
 *     全局只此一份（聊天里的「写文档自动打开」、动态的变更卡合成也用它）。 */
export function jsonField(raw: string | null | undefined, key: string): string {
  const m = String(raw ?? '').match(new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`));
  if (!m) return '';
  try {
    return JSON.parse(`"${m[1]}"`);
  } catch {
    return m[1];
  }
}
