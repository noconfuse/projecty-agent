// 机器人配置面板的「平台描述表」—— 飞书 / 企微 / 钉钉三家的配置弹窗是同一件事，
// 差异只有：原生 id/密钥字段名、状态键前缀、文案、钉钉多一个 robotCode、企微能手填群名
// 且回填后挂「刚刚发现」标、飞书是 REST 拉群 + host 高级字段。
//
// 以后改保存口径 / 状态派生 / 选群方式只动这一张表和 `BotConfigPanel` 一份，别再复制面板。
import type {
  DingtalkGroupBinding,
  DingtalkSettings,
  FeishuGroupBinding,
  FeishuSettings,
  WecomGroupBinding,
  WecomSettings
} from '$lib/api/client';
import type { BotPlatform } from '$lib/stores/bots.svelte';
import { cfg } from '$lib/stores/app.svelte';

export type AnyBotSettings = FeishuSettings | WecomSettings | DingtalkSettings;
export type AnyGroupBinding = FeishuGroupBinding | WecomGroupBinding | DingtalkGroupBinding;

export interface PlatformDesc<S extends AnyBotSettings = AnyBotSettings> {
  platform: BotPlatform;
  /// 表单里的原生 id / 密钥字段名（写草稿、查重都用它们）。
  idField: 'app_id' | 'bot_id' | 'client_id';
  secretField: 'app_secret' | 'secret' | 'client_secret';
  /// 配置数组里这一条的原生 id（trim 后），兼作查重键。
  idOf: (b: S) => string;
  /// 从 `cfg.data` 取这一家的完整列表（只读，写回走 `persistPlatformBots`）。
  list: () => S[];
  /// 新建态的草稿模板（身份在面板里按当前激活连接补上）。
  blank: (connection: string) => S;
  /// 文案。
  labels: {
    createTitle: string;
    dialogAria: string;
    idField: string;
    idPlaceholder: string;
    secretField: string;
    secretPlaceholder: string;
    bothRequired: string;
    dup: string;
  };
  /// 凭证/执行区的**排版即数据**：一个数组 = 一行（两项并排，一项独占整行）。
  /// `model` 那项只在选择内置助手时渲染，被过滤掉后行会自己缩成整行（见 `BotConfigPanel`）。
  /// 钉钉多了 robotCode，所以它的客户端/模型/权限各占整行；企微两两并排。
  rows: BotField[][];
  /// robotCode 只在钉钉有；null = 表单里没有这一项。
  robotCode: null | { label: string; placeholder: string };
  /// 「高级」折叠里那个非默认 host：只有飞书有（私有化部署）。null = 不渲染这一折叠。
  /// 留空 = 走官方域名 ⇒ 保存时字段整个不带（后端 `host` 是 Option，空串会被当成域名）。
  hostField: null | { label: string; placeholder: string };
  /// 群名能不能在绑定行手填（只有企微：官方回调没有群名）。
  groupNameEditable: boolean;
  /// 确认发现群后，绑定行挂不挂「刚刚发现」标（只有企微）。
  rowFreshBadge: boolean;
  /// 群选择方式：企微/钉钉走「发现群」弹窗（被动攒）；飞书有列群 REST，下拉直选。
  chatPicker: 'discover' | 'rest';
}

/// 表单能画的字段种类 —— 加一家新的差异字段在这里加一种，别再复制面板。
export type BotField =
  | 'id'
  | 'secret'
  | 'robot_code'
  | 'connection'
  | 'client'
  | 'model'
  | 'access';

const trim = (v: string | null | undefined): string => (v ?? '').trim();

export const PLATFORMS: Record<BotPlatform, PlatformDesc> = {
  wecom: {
    platform: 'wecom',
    idField: 'bot_id',
    secretField: 'secret',
    idOf: (b) => trim((b as WecomSettings).bot_id),
    list: () => (cfg.data?.wecom ?? []) as unknown as WecomSettings[],
    blank: (connection) => ({
      enabled: true,
      name: '',
      bot_id: '',
      secret: '',
      connection,
      access: 'workdir_write',
      group: []
    }),
    labels: {
      createTitle: '新建企微机器人',
      dialogAria: '企微机器人配置',
      idField: 'Bot ID',
      idPlaceholder: '企微智能机器人的 Bot ID',
      secretField: 'Secret',
      secretPlaceholder: '企微智能机器人的 Secret',
      bothRequired: 'Bot ID 和 Secret 都得填，在企业微信 → 智能机器人里拿。',
      dup: '这个 Bot ID 已经有一个机器人了，直接去改那个。'
    },
    rows: [
      ['id', 'secret'],
      ['connection', 'client'],
      ['model', 'access']
    ],
    robotCode: null,
    hostField: null,
    groupNameEditable: true,
    rowFreshBadge: true,
    chatPicker: 'discover'
  },
  dingtalk: {
    platform: 'dingtalk',
    idField: 'client_id',
    secretField: 'client_secret',
    idOf: (b) => trim((b as DingtalkSettings).client_id),
    list: () => (cfg.data?.dingtalk ?? []) as unknown as DingtalkSettings[],
    blank: (connection) => ({
      enabled: true,
      name: '',
      client_id: '',
      client_secret: '',
      robot_code: '',
      connection,
      access: 'workdir_write',
      group: []
    }),
    labels: {
      createTitle: '新建钉钉机器人',
      dialogAria: '钉钉机器人配置',
      idField: 'Client ID',
      idPlaceholder: '钉钉应用的 Client ID（AppKey）',
      secretField: 'Client Secret',
      secretPlaceholder: '钉钉应用的 Client Secret（AppSecret）',
      bothRequired: 'Client ID 和 Client Secret 都得填，在钉钉开放平台 → 企业内部应用里拿。',
      dup: '这个 Client ID 已经有一个机器人了，直接去改那个。'
    },
    // robotCode 挤进第 2 行 ⇒ 客户端 / 模型 / 权限只能各占整行
    rows: [
      ['id', 'secret'],
      ['robot_code', 'connection'],
      ['client'],
      ['model'],
      ['access']
    ],
    robotCode: { label: 'robotCode（可选）', placeholder: '留空 = 用 Client ID' },
    hostField: null,
    groupNameEditable: false,
    rowFreshBadge: false,
    chatPicker: 'discover'
  },
  feishu: {
    platform: 'feishu',
    idField: 'app_id',
    secretField: 'app_secret',
    idOf: (b) => trim((b as FeishuSettings).app_id),
    list: () => (cfg.data?.feishu ?? []) as unknown as FeishuSettings[],
    blank: (connection) => ({
      enabled: true,
      name: '',
      app_id: '',
      app_secret: '',
      host: '',
      connection,
      access: 'workdir_write',
      group: []
    }),
    labels: {
      createTitle: '新建机器人',
      dialogAria: '机器人配置',
      idField: 'App ID',
      idPlaceholder: 'cli_… · 飞书开放平台 → 自建应用',
      secretField: 'App Secret',
      secretPlaceholder: '自建应用的 App Secret',
      bothRequired: 'App ID 和 App Secret 都得填（飞书开放平台 → 自建应用里拿）。',
      dup: '这个 App ID 已经有一个机器人了，直接去改那个。'
    },
    rows: [
      ['id', 'secret'],
      ['connection', 'client'],
      ['model', 'access']
    ],
    robotCode: null,
    hostField: { label: '飞书 Host', placeholder: 'https://open.feishu.cn' },
    groupNameEditable: false,
    rowFreshBadge: false,
    chatPicker: 'rest'
  }
};

export function platformDesc(p: BotPlatform): PlatformDesc {
  return PLATFORMS[p];
}
