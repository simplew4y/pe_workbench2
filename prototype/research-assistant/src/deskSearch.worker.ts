import { Workbook, ValueType } from 'exceljs'
import { strFromU8, unzipSync } from 'fflate'
import { SaxesParser } from 'saxes'
import { parse } from 'papaparse'
import { format } from 'ssf'
import { checkArchive } from './viewer/office'
import { matchText, type SearchHit } from './searchHit'

function word(bytes: ArrayBuffer, needle: string) {
  checkArchive(bytes)
  const path = 'word/document.xml'
  const xml = unzipSync(new Uint8Array(bytes), { filter: (entry) => entry.name === path })[path]
  const parser = new SaxesParser({ xmlns: true })
  let paragraph = '',
    index = 0,
    reading = false
  let hit: SearchHit | undefined
  // One displayed word can span several runs with different fonts or styles.
  parser.on('opentag', ({ local }) => {
    reading = local === 't'
    if (local === 'tab' || local === 'br') paragraph += ' '
  })
  parser.on('text', (text) => {
    if (reading) paragraph += text
  })
  parser.on('closetag', ({ local }) => {
    reading = false
    if (local !== 'p') return
    index++
    hit ??= matchText(paragraph, needle, '第 ' + index + ' 段')
    paragraph = ''
  })
  parser.write(strFromU8(xml)).close()
  return hit
}

async function workbook(bytes: ArrayBuffer, needle: string) {
  checkArchive(bytes)
  const book = new Workbook()
  await book.xlsx.load(bytes)
  for (const sheet of book.worksheets) {
    let hit: SearchHit | undefined
    sheet.eachRow((row) => {
      if (hit) return
      row.eachCell((cell) => {
        if (hit || (cell.isMerged && cell.master.address !== cell.address)) return
        const at = sheet.name + '!' + cell.address
        const value = cell.type === ValueType.Formula ? cell.result : cell.value
        const parts = [cell.text]
        if (typeof value === 'number' && cell.numFmt) {
          try {
            parts.push(format(cell.numFmt, value))
          } catch {
            /* Keep the stored value. */
          }
        }
        if (cell.type === ValueType.Formula) {
          if (value != null) parts.push(String(value))
          try {
            if (cell.formula) parts.push('=' + cell.formula)
          } catch {
            /* Unresolved shared formula. */
          }
        }
        hit = matchText(parts.join(' '), needle, at, at)
      })
    })
    if (hit) return hit
  }
}

function letters(column: number): string {
  return (
    (column > 26 ? letters(Math.floor((column - 1) / 26)) : '') +
    String.fromCharCode(65 + ((column - 1) % 26))
  )
}

async function search(file: File, needle: string) {
  const ext = file.name.split('.').at(-1)!.toLowerCase()
  if (ext === 'docx') return word(await file.arrayBuffer(), needle)
  if (ext === 'xlsx' || ext === 'xlsm') return workbook(await file.arrayBuffer(), needle)
  const text = await file.text()
  if (ext === 'csv' || ext === 'tsv') {
    let hit: SearchHit | undefined
    let row = 0
    parse<string[]>(text, {
      delimiter: ext === 'csv' ? ',' : '\t',
      step({ data }, parser) {
        row++
        const col = data.findIndex((v) => v.toLowerCase().includes(needle))
        if (col < 0) return
        const at = ext.toUpperCase() + '!' + letters(col + 1) + row
        hit = matchText(data[col], needle, at, at)
        parser.abort()
      },
    })
    return hit
  }
  const hit = matchText(text, needle, '')
  if (hit) {
    const end = text.toLowerCase().indexOf(needle)
    let line = 1
    for (let i = 0; i < end; i++) if (text[i] === '\n' || (text[i] === '\r' && text[i + 1] !== '\n')) line++
    hit.label = '第 ' + line + ' 行'
  }
  return hit
}

self.onmessage = async ({ data }: MessageEvent<{ file: File; needle: string }>) => {
  try {
    self.postMessage({ hit: await search(data.file, data.needle) })
  } catch {
    self.postMessage({ failed: true })
  }
}
