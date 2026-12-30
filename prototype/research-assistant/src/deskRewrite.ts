import { isQuestion, isNegative, unquoted } from './intent.ts'
import { fieldLabels, type Cursor } from './workFocus.ts'
import type { Project, Finding } from './types.ts'
import { revise } from './core.ts'

export function asksRewrite(question: string) {
  const intent = unquoted(question)
  return (
    !isQuestion(question) &&
    !isNegative(question) &&
    /改写|扩写|重写|换种说法|换个说法|重新措辞|改得更|润色/.test(intent) &&
    !/改成[“"「]|替换成|改为|撤销|撤回|不要|后台|假设|如果|定稿|添加标的|打开|导出/.test(question)
  )
}

export function rewriteRequest(p: Project, q: string, cursor?: Cursor): Finding {
  if (!cursor && !/标题|正文/.test(q)) throw Error('请先选中要改写的文字，或指定标题、正文。')
  const field = /标题/.test(q) ? 'title' : /正文/.test(q) ? 'body' : cursor!.field
  if (['questions', 'quote', 'scenario', 'comparison'].includes(field))
    throw Error('请在这一栏指定替换文字。原话和测算内容不会自动改写。')
  const value = p.draft[field] ?? ''
  const current = cursor?.field === field && cursor.value === value ? cursor : undefined
  const selected = current && current.end > current.start
  if (!selected && /选中|所选/.test(q)) throw Error('请先选中稿件中要改写的内容。')
  const caret = current?.start
  const byParagraph = caret != null && !/全文|全部|整篇|整段正文|整篇正文/.test(q)
  const start = selected ? current.start : byParagraph ? value.slice(0, caret).lastIndexOf('\n') + 1 : 0
  const end = selected ? current.end : byParagraph ? (value + '\n').indexOf('\n', caret) : value.length
  const original = value.slice(start, end)
  if (!original.trim()) throw Error('这一段还没有内容，请先填写或选中原文。')
  const id = crypto.randomUUID()
  const title = p.name + ' · ' + fieldLabels[field] + '改写'
  return {
    id,
    at: Date.now(),
    kind: 'answer',
    owner: p.id,
    subjects: p.subjects ?? [p.name],
    topic: 'overview',
    question: q,
    title,
    answer: '正在准备改写建议…',
    why: title + '，仅预览。',
    files: [],
    used: [],
    rows: [],
    gap: '',
    run: {
      key: id,
      phase: 'queue',
      refs: [],
      edit: { field, value, start, end, version: p.releases.length, kind: p.draft.kind },
      scope:
        '文字编辑任务。只改写下面的原文，保留数据、口径、事实、不确定性和原有引用。不得加入新事实。只返回可直接替换的正文，不加说明、引号或标题。\n待改写的原文\n' +
        original,
    },
  }
}

export function applyRewrite(p: Project, f: Finding) {
  const edit = f.run?.edit
  if (!edit || f.run?.phase !== 'completed' || p.id !== f.owner)
    throw Error('请回到对应的工作稿，核对已完成的建议。')
  const { field, value, start, end, kind, version } = edit
  if (p.releases.length !== version || p.draft.kind !== kind || p.draft[field] !== value)
    throw Error('工作稿或定稿版本已经变化，已保留手改。请按最新内容重新选择。')
  const body = f.answer.trim()
  const next = value.slice(0, start) + body + value.slice(end)
  if (!body || next.length > (field === 'title' ? 100 : 8500) || (field === 'title' && body.includes('\n')))
    throw Error('建议超出当前栏目的限制，未写入。')
  return revise(p, { [field]: next })
}
