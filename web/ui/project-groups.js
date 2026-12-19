// Only group projects with both the runner's metadata and a known scenario.
// Project identity is always the backend id, even for repeated question codes.
const scenarios = new Map([
  ['QA', '财报取证与勾稽'],
  ['SYN', '多源交叉核验'],
  ['IC', '财报点评与研究报告'],
  ['QOE', '盈利质量与现金流分析'],
  ['TR', '多轮追踪与新证据更新'],
  ['EXP', '市场预期与业绩偏差'],
  ['MX', '底稿与实际业绩核对'],
  ['DCF', '溯源与复算'],
  ['ST', '估值方法与敏感性分析'],
  ['RS', '真实公司情景测算与反推'],
  ['ED', '估值模型变更与撤销'],
]);

function parseTask(project) {
  const meta = /^Workbench2 v([1-9]\d*(?:\.(?:0|[1-9]\d*))?) · ([^·]+) · (\d{4}-\d{2}-\d{2})(?: · 第\s*([1-9]\d*)\s*轮)?$/.exec(project.note);
  const name = /^([^·]+) · ([A-Z]+)(\d{2,})\s+(.+)$/.exec(project.name);
  if (!meta || !name || !scenarios.has(name[2])) return null;
  const [, version, model, date, round = '1'] = meta; // The first run only recorded its date.
  const [, prefix, scenario, number, title] = name;
  const pilot = prefix === '联调';
  const batch = `${pilot ? '联调' : '第 ' + round + ' 轮'} · ${version === '2' ? '' : 'V' + version + ' · '}${date}`;
  return { project, model, date, round: pilot ? 0 : Number(round), batch, scenario, code: scenario + number, title };
}

export function projectSubtitle(project) {
  const task = parseTask(project);
  return task ? `${task.model} · ${task.batch}` : project.note || '项目';
}

export function groupProjects(projects) {
  const ordinary = [];
  const models = new Map();
  for (const project of projects) {
    const task = parseTask(project);
    if (!task) {
      ordinary.push(project);
      continue;
    }
    const { model, date, round, batch, scenario } = task;
    if (!models.has(model)) models.set(model, { key: model, label: model, count: 0, batches: new Map() });
    const parent = models.get(model);
    parent.count++;
    if (!parent.batches.has(batch)) {
      parent.batches.set(batch, { key: `${model}/${batch}`, label: batch, date, round, count: 0, scenes: new Map() });
    }
    const run = parent.batches.get(batch);
    run.count++;
    if (!run.scenes.has(scenario)) run.scenes.set(scenario, []);
    run.scenes.get(scenario).push(task);
  }
  for (const model of models.values()) {
    model.groups = [...model.batches.values()].sort((a, b) => b.date.localeCompare(a.date) || b.round - a.round);
    for (const run of model.groups) {
      run.groups = [];
      for (const [code, label] of scenarios) {
        const tasks = run.scenes.get(code);
        if (!tasks) continue;
        tasks.sort((a, b) => a.code.localeCompare(b.code, 'en', { numeric: true }));
        run.groups.push({ key: `${run.key}/${code}`, label: `${code} · ${label}`, count: tasks.length, tasks });
      }
    }
  }
  return { ordinary, models: [...models.values()] };
}
