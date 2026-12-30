import { esc } from '../shared/escape.js';

// Render notation as selectable text. Never evaluate a formula or infer a unit.
// Keep the original expression intact if we don't understand the whole group.
const symbols = new Map(Object.entries({
  times: '×', cdot: '·', div: '÷', pm: '±', approx: '≈', neq: '≠',
  le: '≤', leq: '≤', ge: '≥', geq: '≥', to: '→', rightarrow: '→',
  sum: '∑', prod: '∏', infty: '∞', Delta: 'Δ', alpha: 'α', beta: 'β', sigma: 'σ',
  min: 'min', max: 'max', log: 'log', ln: 'ln', left: '', right: '',
  '%': '%', '$': '$', '&': '&', '_': '_', '{': '{', '}': '}',
  ',': ' ', ':': ' ', ';': ' ', ' ': ' ', quad: ' ', qquad: ' ', '!': '',
}));

function grouped(value) {
  return /^(?:[\p{L}\d.,_%]+|\([^()]*\))$/u.test(value) ? value : '(' + value + ')';
}

function linearize(input) {
  const command = /\\([A-Za-z]+|.)/y;
  let pos = 0;
  function group(depth) {
    if (depth > 24) return null;
    if (depth) {
      while (/\s/.test(input[pos])) pos++;
      if (input[pos++] !== '{') return null;
    }
    let out = '';
    while (pos < input.length) {
      const c = input[pos];
      if (c === '}') {
        pos++;
        return depth ? out : null;
      }
      if (c === '{') {
        const value = group(depth + 1);
        if (value == null) return null;
        // TeX can use braces to group parts of a number or a compound exponent.
        out += grouped(value);
        continue;
      }
      if (c !== '\\') {
        out += c;
        pos++;
        continue;
      }
      command.lastIndex = pos;
      const name = command.exec(input)?.[1];
      if (!name) return null;
      pos = command.lastIndex;
      if (symbols.has(name)) {
        const symbol = symbols.get(name);
        // A space can be the word boundary after a TeX command (a\times b).
        if (/^[\p{Sm}·]$/u.test(symbol) && !/\s$/.test(out)) {
          while (/\s/.test(input[pos])) pos++;
        }
        out += symbol;
        continue;
      }
      const value = group(depth + 1);
      if (value == null) return null;
      if (/^(?:text|textrm|textbf|mathrm|mathbf|mathit|operatorname)$/.test(name)) {
        out += value;
      } else if (/^(?:frac|dfrac|tfrac)$/.test(name)) {
        const divisor = group(depth + 1);
        if (!value || !divisor) return null;
        // The fraction itself may be the base of a power or a factor.
        out += '(' + grouped(value) + ' ÷ ' + grouped(divisor) + ')';
      } else if (name === 'sqrt') {
        out += '√(' + value + ')';
      } else return null;
    }
    return depth ? null : out;
  }
  return group(0)?.trim();
}

const display = /^(?:\\\[([^\x60]+?)\\\]|\$\$([^\x60]+?)\$\$)/;
const inline = /^(?:\\\(([^\n\x60]+?)\\\)|\$(?![\s$])((?:\\[^\n]|[^\\$\n\x60])+)(?<!\s)\$(?![A-Za-z\d_$]))/;

function readFormula(src, block) {
  if (src[0] !== '\\' && src[0] !== '$') return;
  const fragment = src.slice(0, 4096);
  const match = display.exec(fragment) || (!block && inline.exec(fragment));
  if (!match) return;
  const raw = match[0];
  if (block && !/^[ \t]*(?:\n|$)/.test(src.slice(raw.length))) return;
  const expr = (match[1] || match[2]).trim();
  // Leave Markdown-escaped labels, page references, prices and cell addresses alone.
  if (!/[\\=+*/^_<>×÷−]/.test(expr) && !/^[A-Za-z]$/.test(expr)) return;
  return { raw, text: linearize(expr) || raw };
}

// A review can quote a whole formula including its original delimiters.
export function displayedQuote(quote) {
  const token = readFormula(quote, false);
  return token?.raw === quote ? token.text : quote;
}

function formula(block) {
  const name = block ? 'displayFormula' : 'inlineFormula';
  return {
    name,
    level: block ? 'block' : 'inline',
    start(src) {
      const index = block ? src.search(/\n(?=\\\[|\$\$)/) : src.search(/\$|\\[([]/);
      if (index >= 0) return block ? index + 1 : index;
    },
    tokenizer(src) {
      if (this.lexer.state.inRawBlock) return;
      const token = readFormula(src, block);
      if (token) return { type: name, ...token };
    },
    renderer({ text }) {
      return block ? '<p>' + esc(text) + '</p>\n' : esc(text);
    },
  };
}

// Tokenize before CommonMark consumes backslashes. A private parser keeps
// previews unchanged and lets Marked handle fenced blocks, code spans and URLs.
export function chatMarkdown(marked) {
  return new marked.Marked({ extensions: [formula(true), formula(false)] });
}
