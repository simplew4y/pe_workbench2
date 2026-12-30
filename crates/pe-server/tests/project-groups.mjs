import assert from 'node:assert/strict';
import test from 'node:test';
import { groupProjects, projectSubtitle } from '../../../web/ui/project-groups.js';

const note = 'Workbench2 v2 · Qwen4 · 2026-12-16';
const row = (id, name, metadata = note) => ({ id, name, note: metadata });

test('unrelated and unrecognized projects retain their original order', () => {
  const input = [
    row('a', '测试'), row('b', 'Q4 · QA01 测试', '个人项目'),
    row('c', 'Q4 · NEW01 测试'), row('d', 'Q4 · IC01 访谈', note + ' 备份'),
  ];
  assert.deepEqual(groupProjects(input), { ordinary: input, models: [] });
});

test('model, round, date and pilot are distinct even for repeated question codes', () => {
  const input = [
    row('pilot', '联调 · QA01 访谈'), row('first', 'Q4 · QA01 访谈'),
    row('second', 'Q4 · QA01 访谈', note + ' · 第 2 轮'),
    row('next', 'Q4 · QA01 访谈', note.replace('16', '17')),
    row('ds', 'DS · QA01 访谈', note.replace('Qwen4', 'DeepSeek')),
  ];
  assert.equal(projectSubtitle(input[2]), 'Qwen4 · 第 2 轮 · 2026-12-16');
  const { ordinary, models } = groupProjects(input);
  assert.equal(ordinary.length, 0);
  assert.deepEqual(models.map(m => [m.label, m.count]), [['Qwen4', 4], ['DeepSeek', 1]]);
  const batches = models.flatMap(m => m.groups);
  assert.equal(new Set(batches.map(b => b.key)).size, 5);
  assert.deepEqual(batches.map(b => b.groups[0].tasks[0].project.id), ['next', 'second', 'first', 'pilot', 'ds']);
});

test('all ten scenarios keep the individual projects, sorted in exam order', () => {
  const codes = ['QA', 'SYN', 'IC', 'QOE', 'TR', 'MX', 'DCF', 'ST', 'RS', 'ED'];
  const input = codes.flatMap(c => [5, 3, 1, 2, 4].map(n => row(c + n, 'Q4 · ' + c + '0' + n + ' 题目'))).reverse();
  const { models } = groupProjects(Object.freeze(input));
  const [run] = models[0].groups;
  assert.equal(run.count, 50);
  assert.deepEqual(run.groups.map(g => g.label.split(' ')[0]), codes);
  for (const g of run.groups) {
    assert.equal(g.count, 5);
    assert.deepEqual(g.tasks.map(t => t.code.slice(-2)), ['01', '02', '03', '04', '05']);
    for (const t of g.tasks) assert.equal(input.includes(t.project), true);
  }
});

test('different benchmark versions do not mix, including expectations questions', () => {
  const v3 = note.replace('v2', 'v3');
  const input = [row('old','Q4 · MX05 旧题'),row('new','Q4 · EXP02 预期差',v3)];
  const {ordinary,models} = groupProjects(input);
  assert.equal(ordinary.length,0);
  assert.equal(models[0].groups.length,2);
  assert.match(projectSubtitle(input[1]),/V3/);
});

test('suite majors, revisions and rounds keep separate project identities', () => {
  const input = ['2.1', '3', '4', '10', '4.1', '4.12', '04', '4.', '4x', '4.1.2']
    .map(v => row(v, 'Q4 · EXP02 预期差', note.replace('v2', 'v' + v)));
  input.push(row('r2', 'Q4 · EXP02 预期差', note.replace('v2', 'v4') + ' · 第 2 轮'));
  const { ordinary, models } = groupProjects(input);
  assert.deepEqual(ordinary.map(p => p.id), ['04', '4.', '4x', '4.1.2']);
  const batches = models[0].groups;
  assert.equal(batches.length, 7);
  assert.ok(batches.every(b => b.count === 1 && b.groups[0].tasks[0].code === 'EXP02'));
  assert.equal(projectSubtitle(input[0]), 'Qwen4 · 第 1 轮 · V2.1 · 2026-12-16');
  assert.equal(projectSubtitle(input.at(-1)), 'Qwen4 · 第 2 轮 · V4 · 2026-12-16');
});
