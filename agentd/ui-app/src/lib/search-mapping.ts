import type { SearchSettings } from '$lib/api/client';

export interface SearchMapping {
  query: string;
  results: string;
  title: string;
  url: string;
  snippet: string;
}

export const DEFAULT_SEARCH_MAPPING: SearchMapping = {
  query: 'q',
  results: 'results',
  title: 'title',
  url: 'url',
  snippet: 'snippet'
};

export type ParsedSearchMapping =
  | { ok: true; value: SearchMapping }
  | { ok: false; error: string };

export function searchMappingOf(search: SearchSettings): SearchMapping {
  return {
    query: search.query_param?.trim() || DEFAULT_SEARCH_MAPPING.query,
    results: search.results_path?.trim() || DEFAULT_SEARCH_MAPPING.results,
    title: search.title_field?.trim() || DEFAULT_SEARCH_MAPPING.title,
    url: search.url_field?.trim() || DEFAULT_SEARCH_MAPPING.url,
    snippet: search.snippet_field?.trim() || DEFAULT_SEARCH_MAPPING.snippet
  };
}

export function formatSearchMapping(search: SearchSettings): string {
  return JSON.stringify(searchMappingOf(search), null, 2);
}

export function parseSearchMapping(text: string): ParsedSearchMapping {
  let input: unknown;
  try {
    input = JSON.parse(text);
  } catch {
    return { ok: false, error: 'JSON 格式不正确，请检查括号、引号和逗号。' };
  }
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return { ok: false, error: '字段映射必须是一个 JSON 对象。' };
  }
  const allowed = new Set(Object.keys(DEFAULT_SEARCH_MAPPING));
  if (Object.keys(input).some((key) => !allowed.has(key))) {
    return { ok: false, error: '只能包含 query、results、title、url、snippet。' };
  }
  const source = input as Record<string, unknown>;
  const value = {} as SearchMapping;
  for (const key of Object.keys(DEFAULT_SEARCH_MAPPING) as (keyof SearchMapping)[]) {
    if (typeof source[key] !== 'string' || !source[key].trim()) {
      return { ok: false, error: `${key} 必须是非空字符串。` };
    }
    value[key] = source[key].trim();
  }
  return { ok: true, value };
}

export function applySearchMapping(search: SearchSettings, mapping: SearchMapping) {
  search.query_param = mapping.query;
  search.results_path = mapping.results;
  search.title_field = mapping.title;
  search.url_field = mapping.url;
  search.snippet_field = mapping.snippet;
}
