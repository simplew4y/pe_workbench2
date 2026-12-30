import { useMemo, useState } from 'react'
import type { Inputs } from '../api'
import { display } from './Sheet'
import { makeCase, type Book } from './xlsx'

type Props = {
  book: Book
  inputs: Inputs
  goal: string
  jump: (ref: string) => void
  original: Book['original']
  run: Book['original']
}

// Follow actual references, including indirect dependencies across sheets. No
// financial layout, statement identity or implied input is assumed here.
function trace(book: Book, goal: string) {
  const seen = new Set([goal])
  const drivers: string[] = [],
    formulas: string[] = []
  for (const ref of seen) {
    const sources = book.engine.reads.get(ref)
    if (sources) {
      formulas.push(ref)
      for (const source of sources) seen.add(source)
    } else if (Object.hasOwn(book.initial, ref) && !book.cells.get(ref)?.lock) drivers.push(ref)
  }
  return { drivers, formulas }
}

export function LinkedModel(props: Props) {
  const [open, show] = useState(false)
  return (
    <details className="bk-linked" onToggle={(event) => show(event.currentTarget.open)}>
      <summary>查看跨表联动与敏感性试算</summary>
      {open && <Linked {...props} />}
    </details>
  )
}

function Linked({ book, inputs, goal, jump, original, run }: Props) {
  const { drivers, formulas } = useMemo(() => trace(book, goal), [book, goal])
  const label = (ref: string) =>
    [book.cells.get(ref)?.label, book.cells.get(ref)?.period, ref].filter(Boolean).join(' · ')
  const fmt = (ref: string, n?: number) => display(n, book.cells.get(ref))
  const first = drivers.find((ref) => /毛利率|gross margin/i.test(label(ref))) || drivers[0]
  const second =
    drivers.find((ref) => ref !== first && /WACC|折现率/i.test(label(ref))) ||
    drivers.find((ref) => ref !== first)
  const [rows, setRows] = useState(first)
  const [columns, setColumns] = useState(second || '')
  const [rowStep, setRowStep] = useState('1'),
    [columnStep, setColumnStep] = useState('1')
  const [point, setPoint] = useState([1, 1])
  const [limit, setLimit] = useState(12)
  const [snapshot, setSnapshot] = useState<Inputs>()
  const trial = useMemo(() => {
    if (snapshot !== inputs || !rows || !columns || rows === columns) return
    function axis(ref: string, step: string) {
      const tick = Number(step) / (book.cells.get(ref)?.percent ? 100 : 1)
      return [-1, 0, 1].map((i) => inputs[ref] + i * tick)
    }
    const y = axis(rows, rowStep),
      x = axis(columns, columnStep)
    const model = makeCase(book, goal, [])
    const cells = y.map((r) => x.map((c) => model.calculate({ ...inputs, [rows]: r, [columns]: c })))
    return { x, y, cells }
  }, [snapshot, inputs, rows, columns, rowStep, columnStep, book, goal])
  const selected = trial?.cells[point[0]][point[1]]
  const center = trial?.cells[1][1]
  const delta =
    selected?.target !== undefined && center?.target !== undefined
      ? selected.target - center.target
      : undefined

  function control(
    axis: string,
    ref: string,
    setRef: (ref: string) => void,
    step: string,
    setStep: (value: string) => void,
  ) {
    return (
      <div className="bk-line">
        <label>
          {axis}　
          <select
            aria-label={axis + '变量'}
            value={ref}
            onChange={(e) => {
              setSnapshot(undefined)
              setRef(e.target.value)
            }}
          >
            {drivers.map((driver) => (
              <option key={driver} value={driver}>
                {label(driver)}
              </option>
            ))}
          </select>
        </label>
        <label>
          步长　
          <input
            type="number"
            aria-label={axis + '步长'}
            value={step}
            min="0"
            step="any"
            onChange={(e) => {
              setSnapshot(undefined)
              setStep(e.target.value)
            }}
          />
          {book.cells.get(ref)?.percent ? ' 个百分点' : ' 原表单位'}
        </label>
      </div>
    )
  }
  return (
    <>
      <p>沿 {goal} 的引用关系查看各工作表的公式结果。左列为已确认值，右列含当前试算。</p>
      <div className="bk-flow">
        {formulas.slice(0, limit).map((ref) => (
          <div key={ref}>
            <button title={book.cells.get(ref)?.formula} onClick={() => jump(ref)}>
              {label(ref)}
            </button>
            <span>{fmt(ref, original.values.get(ref))}</span>
            <strong>{fmt(ref, run.values.get(ref))}</strong>
          </div>
        ))}
      </div>
      {formulas.length > limit && (
        <button onClick={() => setLimit(limit + 24)}>继续查看公式（共 {formulas.length} 项）</button>
      )}
      {drivers.length < 2 ? (
        <p>当前目标的引用链中，明确可调整的预测输入不足两项，无法生成双因素试算表。</p>
      ) : (
        <>
          <p>选择两个预测输入，按工作簿原公式试算目标值。试算不改变草案或已确认版本。</p>
          {control('行', rows, setRows, rowStep, setRowStep)}
          {control('列', columns, setColumns, columnStep, setColumnStep)}
          <button
            className="bk-primary"
            disabled={
              rows === columns ||
              ![rowStep, columnStep].every((n) => Number.isFinite(Number(n)) && Number(n) > 0)
            }
            onClick={() => {
              setPoint([1, 1])
              setSnapshot(inputs)
            }}
          >
            计算九种情景
          </button>
          {trial && (
            <>
              <table aria-label="工作簿敏感性试算">
                <thead>
                  <tr>
                    <th>{goal}</th>
                    {trial.x.map((n, i) => (
                      <th key={i}>{fmt(columns, n)}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {trial.y.map((n, i) => (
                    <tr key={i}>
                      <th>{fmt(rows, n)}</th>
                      {trial.cells[i].map((result, j) => (
                        <td key={j}>
                          <button
                            aria-pressed={point[0] === i && point[1] === j}
                            onClick={() => setPoint([i, j])}
                          >
                            {result.valid ? fmt(goal, result.target) : '待核对'}
                          </button>
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
              <p>
                {rows} 取 {fmt(rows, trial.y[point[0]])}，{columns} 取 {fmt(columns, trial.x[point[1]])}。
                {delta === undefined
                  ? selected?.error || center?.error
                  : goal + ' 较中心情景变化 ' + fmt(goal, delta) + '。'}
              </p>
            </>
          )}
        </>
      )}
    </>
  )
}
