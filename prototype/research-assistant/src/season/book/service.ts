import { apiUrl, deskRequest } from '../../deskApi'
import type { BookLedger, Notice } from '../api'
import type { Book } from './xlsx'

export type ListedBook = {
  original: string
  id: string
  version: number
  name: string
  saved: boolean
  scope?: string
}
type State = ListedBook & { sha256: string; original: string; events: unknown[] }
const base = '/api/desk-book'
const scopes = new WeakMap<File, string>()

export function listBooks() {
  return deskRequest<ListedBook[]>(base)
}

export async function fromList(item: ListedBook) {
  const id = encodeURIComponent(item.id)
  const url = item.saved
    ? base + '/' + id + '/1'
    : '/api/materials/' + id + '/versions/' + item.version + '/file'
  const response = await fetch(apiUrl(url), { cache: 'no-store' })
  if (!response.ok) throw Error('找不到原件，请重新核对资料版本。')
  const file = new File([await response.blob()], item.name)
  if (item.scope) scopes.set(file, item.scope)
  return file
}

export async function connectBook(file: File, book: Book, notice?: Notice): Promise<BookLedger> {
  const scope = notice
    ? [notice.name, notice.code, notice.period].filter(Boolean).join(' · ')
    : scopes.get(file) || ''
  const url = base + '/open?' + new URLSearchParams({ name: file.name, scope })
  const response = await fetch(apiUrl(url), { method: 'POST', body: file })
  if (!response.ok) {
    const detail = await response.json().catch(() => null)
    throw Error(detail?.error || '无法在当前项目登记工作副本。')
  }
  let state: State = await response.json()
  if ('xlsx:' + state.original !== book.id) throw Error('项目中的原件与选中的工作簿不符。')
  const path = base + '/' + encodeURIComponent(state.id)
  return {
    id: state.id,
    scope,
    get raw() {
      return JSON.stringify(state.events)
    },
    get version() {
      return state.version
    },
    get hash() {
      return state.sha256
    },
    url: (version) => apiUrl(path + '/' + version),
    async save(event, expectedTarget) {
      const next = await deskRequest<State>(path + '/decisions', {
        seq: state.events.length,
        baseVersion: state.version,
        baseSha256: state.sha256,
        event,
        expectedTarget,
      })
      if (
        next.id !== state.id ||
        next.original !== state.original ||
        next.events.length !== state.events.length + 1
      )
        throw Error('审批记录已变化，请重新打开项目工作簿。')
      state = next
    },
  }
}
