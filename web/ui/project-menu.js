import { esc, icon } from './shared/dom.js';
import { groupProjects } from './project-groups.js';

const expanded = new Set();

export function toggleProjectGroup(button) {
  const key = button.dataset.projectGroup;
  const open = !expanded.has(key);
  if (open) expanded.add(key);
  else expanded.delete(key);
  button.setAttribute('aria-expanded', String(open));
  button.nextElementSibling.hidden = !open;
  if (open) button.parentElement.scrollIntoView({ block: 'nearest' });
}

function projectRow(project, activeId, task) {
  const active = project.id === activeId;
  const check = `<span class="proj-check" aria-hidden="true">${icon('check', 12)}</span>`;
  const content = task
    ? `<span class="proj-code">${esc(task.code)}</span><span class="proj-name">${esc(task.title)}</span>`
    : `<span class="proj-mark" aria-hidden="true">${esc((project.name || '项').trim().slice(0, 1))}</span>
       <span class="proj-text"><span class="proj-name">${esc(project.name)}</span><span class="proj-note">${esc(project.note || '项目')}</span></span>`;
  return `<button class="menu-item proj-item${task ? ' proj-task' : ''}${active ? ' is-on' : ''}"
    data-project="${esc(project.id)}" data-accent="${esc(project.accent || 'slate')}" role="menuitem"
    aria-current="${active}" title="${esc(project.name)}">${content}${check}</button>`;
}

function folderRow(group, activeId) {
  const open = expanded.has(group.key);
  const children = group.tasks
    ? group.tasks.map(task => projectRow(task.project, activeId, task))
    : group.groups.map(child => folderRow(child, activeId));
  return `<div class="proj-folder">
    <button class="menu-item proj-toggle" role="menuitem" data-project-group="${esc(group.key)}" aria-expanded="${open}">
      ${icon('chevron-right', 14)}<span class="proj-name">${esc(group.label)}</span>
      <span class="proj-count">${group.count}</span>
    </button>
    <div class="proj-children" role="group" aria-label="${esc(group.label)}"${open ? '' : ' hidden'}>${children.join('')}</div>
  </div>`;
}

export function projectMenuHTML(projects, activeId) {
  if (!projects.length) return '<div class="sess-empty">还没有项目</div>';
  const { ordinary, models } = groupProjects(projects);
  const rows = ordinary.map(project => projectRow(project, activeId));
  if (models.length) {
    rows.push('<div class="ws-menu-label proj-section">评测项目</div>');
    for (const model of models) rows.push(folderRow(model, activeId));
  }
  return rows.join('');
}
