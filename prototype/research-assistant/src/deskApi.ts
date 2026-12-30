// The Rust build uses its own origin. Offline previews never probe a user's local server.
export const live = import.meta.env?.MODE === 'desk'
export const projectId = live ? new URLSearchParams(location.search).get('project') || 'default' : 'default'
export function apiUrl(path: string) {
  const url = new URL(path, location.origin)
  if (url.origin !== location.origin) throw Error('请使用本工作台的接口')
  url.searchParams.set('project', projectId)
  return url.pathname + url.search
}
export async function deskRequest<T>(path: string, data?: object, signal?: AbortSignal): Promise<T> {
  const response = await fetch(apiUrl(path), {
    ...(data !== undefined && {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(data),
    }),
    signal,
    cache: 'no-store',
  })
  if (!response.ok) {
    const detail = await response.json().catch(() => null)
    throw Error(detail?.error || '工作台请求失败（' + response.status + '）')
  }
  return response.json()
}
