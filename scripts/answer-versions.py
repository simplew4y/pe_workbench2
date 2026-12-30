"""Read one turn's answer versions locally, without running the model."""

import argparse
import hashlib
import json
import sqlite3
from pathlib import Path

STAGES = {
    'first': '首稿',
    'compression_candidate': '压缩候选',
    'review': '送审稿',
    'repair_candidate': '修订候选',
    'workbook_candidate': '工作簿修订候选',
    'adopted': '采纳稿',
    'rollback': '回退稿',
    'final': '交付正文',
}


def read_versions(path, project, turn):
    db = sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)
    try:
        if not db.execute("SELECT 1 FROM sqlite_schema WHERE name='answer_versions'").fetchone():
            return None
        row = db.execute(
            'SELECT payload_json FROM answer_versions WHERE project_id=? AND turn_id=?',
            (project, turn),
        ).fetchone()
        return json.loads(row[0]) if row else None
    finally:
        db.close()


def main():
    parser = argparse.ArgumentParser(description='只读查看本地项目内指定轮次的各版答文')
    parser.add_argument('database', type=Path, help='项目的 research.sqlite')
    parser.add_argument('project', help='项目 ID')
    parser.add_argument('turn', help='轮次 ID')
    args = parser.parse_args()
    versions = read_versions(args.database, args.project, args.turn)
    if not versions or not versions['steps']:
        parser.exit(1, '未找到该轮次的版本记录。历史轮次不会补造初稿。\n')
    shown = {}
    for index, step in enumerate(versions['steps'], 1):
        digest = step['sha256']
        title = STAGES.get(step['stage'], step['stage'])
        print(f"\n{index}. {title}　{digest[:12]}")
        if step['blockers']:
            print('本地阻断　' + '、'.join(step['blockers']))
        body = versions['texts'].get(digest)
        if body is None:
            print('只保留了摘要。')
        elif digest in shown:
            print(f'与第 {shown[digest]} 步正文相同。')
        elif hashlib.sha256(body.encode()).hexdigest() != digest:
            parser.exit(1, '正文与记录的摘要不一致，已停止显示。\n')
        else:
            shown[digest] = index
            print(body)


if __name__ == '__main__':
    main()
