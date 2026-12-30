import type { Evidence, Finding, State, Project } from './types.ts'
import { newProject } from './examples.ts'
import { creationTarget } from './intent.ts'
import { filedUnder } from './filing.ts'

// Entity detection and archival are local. Only the Rust delivery can supply an answer.
export function stageResearch(
  state: State,
  input: Finding,
  uploads: Evidence[],
  candidates: Evidence[],
  scope?: string,
) {
  const { subjects, question } = input
  const files = uploads.map((d) =>
    d.entities?.length || !subjects.length ? d : { ...d, entities: subjects },
  )
  const wanted = [...files]
  // Keep every explicit selection. In inferred context prefer the newest
  // identically named version for a given company. Never drop it from the archive.
  const key = (d: Evidence) => JSON.stringify([filedUnder(state, d).sort(), d.original?.name || d.ref])
  const versions = new Set(files.map(key))
  for (const doc of candidates) {
    if (
      !filedUnder(state, doc).some((n) => subjects.includes(n)) ||
      versions.has(key(doc)) ||
      wanted.some((d) => d.ref === doc.ref)
    )
      continue
    versions.add(key(doc))
    wanted.push(doc)
  }
  const old = state.projects.find(
    (p) =>
      p.id !== '__desk__' &&
      p.subjects &&
      p.subjects.length === subjects.length &&
      p.subjects.every((n) => subjects.includes(n)),
  )
  const docs = [...(old?.docs ?? [])]
  for (const d of wanted) if (!docs.some((x) => x.ref === d.ref)) docs.push(d)
  const name = subjects.join('、') || '综合研究'
  const created = newProject(name, question, docs, state.settings, crypto.randomUUID())
  const project: Project = old
    ? { ...old, docs }
    : {
        ...created,
        subjects,
        automatic: true,
        last: 'draft',
        headline: name,
        interpretation: '',
        gap: '',
        draft: {
          ...created.draft,
          title: name + '研究稿',
          body: '',
          analysis: '',
          challenge: '',
          questions: '',
          sources: [],
        },
      }
  const simple = !question || creationTarget(question) !== undefined
  const title = question || name + ' · 已添加资料'
  const entry: Finding = {
    ...input,
    owner: project.id,
    kind: 'study',
    title,
    why: files.length ? '已归档 ' + files.length + ' 份资料' : '',
    answer: simple
      ? files.length
        ? '资料已保存。想先核对什么问题？'
        : '已添加研究标的，可以继续提问或补充资料。'
      : '正在准备研究材料…',
    ...(simple
      ? {}
      : {
          run: {
            key: input.id,
            refs: wanted.filter((d) => d.original || d.local).map((d) => d.ref!),
            phase: 'queue' as const,
            scope,
          },
        }),
  }
  const projects = state.projects.filter(
    (p) =>
      p.id !== project.id &&
      (p.id !== '__desk__' || p.notes.length || p.docs.length || p.job || p.draft.body.trim()),
  )
  return {
    ...state,
    projects: [project, ...projects],
    entries: [...(state.entries ?? []), entry],
    loose: (state.loose ?? []).filter((d) => !docs.some((x) => x.ref === d.ref)),
  }
}
