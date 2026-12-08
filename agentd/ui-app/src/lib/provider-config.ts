import type { Config } from '$lib/api/client';

/** 表单（`ProviderKeyForm`）交出来的一组值。 */
export interface ProviderFormValue {
  provider: string;
  api_key: string;
  host: string;
  models: string[];
  vision_models: string[];
  model_contexts?: Record<string, number>;
  model_outputs?: Record<string, number>;
  /** 上下文预算（模型 id → token 数）：每步最多发多少上文。空缺 = 用满窗口。 */
  model_budgets?: Record<string, number>;
}

/**
 * 把一张 provider 表单写进一份配置：记 key、设成激活 provider、挑一个激活模型。
 *
 * 设置弹窗（改草稿）和首跑引导（直接落盘）都走这一处 —— 两份映射各写一份迟早
 * 在 `verified_models` / `model_contexts` 这种字段上漂开。
 */
export function applyProvider(config: Config, v: ProviderFormValue) {
  const prev = config.assistant.keys?.[v.provider];
  const sameKey = !!prev && prev.api_key === v.api_key && (prev.host ?? '') === v.host;
  config.assistant.keys = {
    ...(config.assistant.keys ?? {}),
    [v.provider]: {
      api_key: v.api_key,
      host: v.host || null,
      models: v.models,
      // 换了 key（或 host）⇒ 之前「测过能用」的结论作废。
      verified_models: sameKey ? (prev.verified_models ?? []) : [],
      // 端点全量名单缓存：同一把 key 保留，换了 key 旧的不再可信。
      available_models: sameKey ? (prev.available_models ?? []) : [],
      vision_models: v.vision_models,
      // 实测的窗口 / 输出上限：这次探测带来的用新的，没带来的（编辑老数据）保留。
      model_contexts: {
        ...(sameKey ? (prev.model_contexts ?? {}) : {}),
        ...(v.model_contexts ?? {})
      },
      model_outputs: {
        ...(sameKey ? (prev.model_outputs ?? {}) : {}),
        ...(v.model_outputs ?? {})
      },
      // 上下文预算（按模型）：跟窗口 / 输出同一套合并规矩。
      model_budgets: {
        ...(sameKey ? (prev.model_budgets ?? {}) : {}),
        ...(v.model_budgets ?? {})
      }
    }
  };
  // 刚配完肯定想用它。
  config.assistant.active_provider = v.provider;
  // 「测过能用」的第一个；一次都没测过就落到「想用」的第一个。
  const k = config.assistant.keys[v.provider];
  config.assistant.active_model = k?.verified_models?.[0] ?? k?.models?.[0] ?? null;
}