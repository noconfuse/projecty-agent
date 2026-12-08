<script lang="ts">
  // 权限档选择器（**表单里用**）：定时任务配置弹窗 / 飞书机器人 / 企微机器人共用这一个。
  //
  // 为什么也走自绘下拉：跟 `ClientSelect` 同一个理由 —— WKWebView 里原生 `<select>`
  // 的弹出层不受控、跟主题也对不上（`MEMORY-frontend`）。
  //
  // 三档口径跟后端 `assistant::local::Access` **一字不差**（2026-10-23 用户拍板）：
  // - `read_only`      只读：不能写文件、不能跑命令；
  // - `workdir_write`  **默认权限**：工作目录内读写，敏感文件 / 目录外 / 删东西 / 丢改动**要授权**
  //                    （自动执行没人可问 ⇒ 一律拒）；
  // - `full_access`    完全访问：敏感文件不问，目录外也可读写，删东西 / 丢改动也不问。
  //
  // ⚠️ 选哪个档不是「建议」：这条任务的到点执行吃这个档，卡片上也要原样显示。
  import Dropdown, { type DdOption } from '$lib/components/Dropdown.svelte';
  import { confirmFullAccess } from '$lib/accessRisk';

  let {
    value = 'workdir_write',
    onchange,
    disabled = false
  }: {
    value?: AccessKind;
    onchange: (v: AccessKind) => void;
    disabled?: boolean;
  } = $props();

  // 跟后端 `Access` 的 serde 字面量一致（snake_case）。
  export type AccessKind = 'read_only' | 'workdir_write' | 'full_access';

  // 只留档名，不带解释（2026-10-24 用户：下拉里的描述全部去掉）。
  // 顺序 = 从紧到松，默认那档放中间。
  const OPTIONS: DdOption[] = [
    { value: 'read_only', label: '只读' },
    { value: 'workdir_write', label: '默认权限' },
    { value: 'full_access', label: '完全访问' }
  ];

  /** 选「完全访问」先弹风险确认（2026-10-27 用户：开启完全访问要让用户知道他放开意味着什么）。
   *  确认 ⇒ 才调 `onchange`；取消 ⇒ 不调，`value` 不动、下拉显示自然停在原档。
   *  ⚠️ 正在跑中的风险弹窗复选不影响这里 —— `askRisk` 内部会把上一个没决的当「取消」收掉。 */
  async function onPick(v: string) {
    if (v !== 'full_access') {
      onchange(v as AccessKind);
      return;
    }
    // 清单和 `$lib/accessRisk` 那份是同一个（会话底栏那枚开关共用）；这一处是无人值守的
    // 定时任务 / 机器人 ⇒ 默认权限下这些操作**没人可问，本来就被直接拒绝**（2026-10-23 拍板），
    // 所以这一档对它的意义是「不再被拒」。
    const ok = await confirmFullAccess(
      '开启后，这条任务到点执行时不再拦截敏感文件、目录外路径、删文件和丢弃改动。',
      '拒绝'
    );
    if (ok) onchange('full_access');
  }
</script>

<Dropdown
  {value}
  options={OPTIONS}
  placeholder="选权限档"
  emptyText="没有可选项"
  emptyIcon="shield"
  {disabled}
  onpick={onPick}
/>
