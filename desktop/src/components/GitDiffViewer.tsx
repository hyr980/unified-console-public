import { useMemo } from 'react';

export interface DiffSpan {
  text: string;
  highlight?: boolean;
}

export interface DiffRow {
  kind: 'file' | 'hunk' | 'add' | 'del' | 'context' | 'meta';
  oldNo?: number;
  newNo?: number;
  sign: string;
  text: string;
  spans?: DiffSpan[];
}

const HUNK_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/;

/** 计算两行相邻删除/新增之间的行内高亮切片（共同前缀 + 共同后缀，中间差异标亮） */
function computeInlinePair(oldStr: string, newStr: string): [DiffSpan[], DiffSpan[]] {
  if (!oldStr || !newStr || oldStr === newStr) {
    return [[{ text: oldStr }], [{ text: newStr }]];
  }
  const minLen = Math.min(oldStr.length, newStr.length);
  let prefix = 0;
  while (prefix < minLen && oldStr[prefix] === newStr[prefix]) prefix += 1;

  let suffix = 0;
  const maxSuffix = minLen - prefix;
  while (
    suffix < maxSuffix &&
    oldStr[oldStr.length - 1 - suffix] === newStr[newStr.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  // 如果整行几乎全不一样（共同前后缀占比太低），不做碎裂高亮，直接整行底色更清爽
  const shared = prefix + suffix;
  if (shared === 0 || shared * 5 < Math.max(oldStr.length, newStr.length)) {
    return [[{ text: oldStr }], [{ text: newStr }]];
  }

  const build = (str: string): DiffSpan[] => {
    const out: DiffSpan[] = [];
    if (prefix > 0) out.push({ text: str.slice(0, prefix) });
    const midEnd = str.length - suffix;
    if (midEnd > prefix) out.push({ text: str.slice(prefix, midEnd), highlight: true });
    if (suffix > 0) out.push({ text: str.slice(midEnd) });
    return out;
  };

  return [build(oldStr), build(newStr)];
}

/** 把 unified diff 文本解析成带旧/新行号与行内词级高亮的结构化行列表 */
export function parseUnifiedDiff(patch: string, hideFileHeader = false): DiffRow[] {
  if (!patch.trim()) return [];
  const rawLines = patch.replace(/\r\n/g, '\n').split('\n');
  const rows: DiffRow[] = [];
  let oldLine = 0;
  let newLine = 0;
  let inHunk = false;

  for (let i = 0; i < rawLines.length; i += 1) {
    const line = rawLines[i];
    if (i === rawLines.length - 1 && line === '') continue;

    if (line.startsWith('diff --git ')) {
      inHunk = false;
      if (!hideFileHeader) {
        const m = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
        rows.push({ kind: 'file', sign: '', text: m ? m[2] : line.slice(11) });
      }
      continue;
    }

    if (
      !inHunk &&
      (line.startsWith('index ') || line.startsWith('--- ') || line.startsWith('+++ '))
    ) {
      continue;
    }

    const hunkMatch = HUNK_RE.exec(line);
    if (hunkMatch) {
      oldLine = Number.parseInt(hunkMatch[1], 10);
      newLine = Number.parseInt(hunkMatch[2], 10);
      inHunk = true;
      rows.push({ kind: 'hunk', sign: '@@', text: line });
      continue;
    }

    if (!inHunk) {
      if (
        line.startsWith('new file mode') ||
        line.startsWith('deleted file mode') ||
        line.startsWith('rename from ') ||
        line.startsWith('rename to ') ||
        line.startsWith('Binary files ')
      ) {
        rows.push({ kind: 'meta', sign: '', text: line });
      } else if (line.trim()) {
        // 纯新建未跟踪文件等无 hunk 头时的兜底展示
        if (line.startsWith('+')) {
          newLine += 1;
          rows.push({ kind: 'add', newNo: newLine, sign: '+', text: line.slice(1) });
        } else if (line.startsWith('-')) {
          oldLine += 1;
          rows.push({ kind: 'del', oldNo: oldLine, sign: '-', text: line.slice(1) });
        } else {
          rows.push({ kind: 'meta', sign: '', text: line });
        }
      }
      continue;
    }

    if (line.startsWith('+')) {
      rows.push({ kind: 'add', newNo: newLine, sign: '+', text: line.slice(1) });
      newLine += 1;
    } else if (line.startsWith('-')) {
      rows.push({ kind: 'del', oldNo: oldLine, sign: '-', text: line.slice(1) });
      oldLine += 1;
    } else if (line.startsWith('\\ No newline at end of file')) {
      rows.push({ kind: 'meta', sign: '', text: line });
    } else {
      const content = line.startsWith(' ') ? line.slice(1) : line;
      rows.push({ kind: 'context', oldNo: oldLine, newNo: newLine, sign: ' ', text: content });
      oldLine += 1;
      newLine += 1;
    }
  }

  // 对相邻的连续删除块与新增块做 1:1 行内差异标亮（GitHub Desktop 风格）
  let idx = 0;
  while (idx < rows.length) {
    if (rows[idx].kind !== 'del') {
      idx += 1;
      continue;
    }
    const delStart = idx;
    while (idx < rows.length && rows[idx].kind === 'del') idx += 1;
    const delCount = idx - delStart;

    const addStart = idx;
    while (idx < rows.length && rows[idx].kind === 'add') idx += 1;
    const addCount = idx - addStart;

    if (delCount > 0 && delCount === addCount && delCount <= 8) {
      for (let k = 0; k < delCount; k += 1) {
        const [delSpans, addSpans] = computeInlinePair(
          rows[delStart + k].text,
          rows[addStart + k].text,
        );
        rows[delStart + k].spans = delSpans;
        rows[addStart + k].spans = addSpans;
      }
    }
  }

  return rows;
}

/** GitHub Desktop 风格增删统计（+N -M 与 5 格比例方块） */
export function GitDiffStatBadge({ added, removed }: { added: number; removed: number }) {
  const total = added + removed;
  if (total === 0) return null;
  const slots = 5;
  const addBlocks = added === 0 ? 0 : Math.max(1, Math.min(slots - (removed > 0 ? 1 : 0), Math.round((added / total) * slots)));
  const delBlocks = removed === 0 ? 0 : Math.max(1, Math.min(slots - addBlocks, Math.round((removed / total) * slots)));
  const emptyBlocks = Math.max(0, slots - addBlocks - delBlocks);

  return (
    <span className="git-diff-stat mono" aria-label={`新增 ${added} 行，删除 ${removed} 行`}>
      {added > 0 && <span className="git-diff-stat-add">+{added}</span>}
      {removed > 0 && <span className="git-diff-stat-del">-{removed}</span>}
      <span className="git-diff-blocks" aria-hidden>
        {Array.from({ length: addBlocks }).map((_, i) => (
          <span key={`a${i}`} className="git-diff-block" data-kind="add" />
        ))}
        {Array.from({ length: delBlocks }).map((_, i) => (
          <span key={`d${i}`} className="git-diff-block" data-kind="del" />
        ))}
        {Array.from({ length: emptyBlocks }).map((_, i) => (
          <span key={`e${i}`} className="git-diff-block" data-kind="empty" />
        ))}
      </span>
    </span>
  );
}

/** GitHub Desktop 风格红绿统一 Diff 视图（含双栏行号 + 行内词级高亮） */
export function GitDiffViewer({
  patch,
  hideFileHeader = true,
  maxHeight = 320,
  embedded = false,
  emptyText = '（没有文本差异）',
}: {
  patch: string;
  hideFileHeader?: boolean;
  maxHeight?: number | 'none';
  embedded?: boolean;
  emptyText?: string;
}) {
  const rows = useMemo(() => parseUnifiedDiff(patch, hideFileHeader), [patch, hideFileHeader]);

  if (rows.length === 0) {
    return (
      <div className="git-diff-empty mono">
        {emptyText}
      </div>
    );
  }

  return (
    <div
      className="git-diff-box git-diff-reveal mono"
      data-embedded={embedded || undefined}
      style={maxHeight === 'none' ? undefined : { maxHeight }}
    >
      <div className="git-diff-table" role="region" aria-label="代码差异对比">
        {rows.map((row, idx) => {
          if (row.kind === 'file') {
            return (
              <div key={idx} className="git-diff-row git-diff-file-banner" data-kind="file">
                <span className="git-diff-gutter git-diff-gutter-old" />
                <span className="git-diff-gutter git-diff-gutter-new" />
                <span className="git-diff-sign" />
                <span className="git-diff-code">{row.text}</span>
              </div>
            );
          }
          if (row.kind === 'hunk') {
            return (
              <div key={idx} className="git-diff-row" data-kind="hunk">
                <span className="git-diff-gutter git-diff-gutter-old">···</span>
                <span className="git-diff-gutter git-diff-gutter-new">···</span>
                <span className="git-diff-sign" />
                <span className="git-diff-code">{row.text}</span>
              </div>
            );
          }
          if (row.kind === 'meta') {
            return (
              <div key={idx} className="git-diff-row" data-kind="meta">
                <span className="git-diff-gutter git-diff-gutter-old" />
                <span className="git-diff-gutter git-diff-gutter-new" />
                <span className="git-diff-sign" />
                <span className="git-diff-code">{row.text}</span>
              </div>
            );
          }
          return (
            <div key={idx} className="git-diff-row" data-kind={row.kind}>
              <span className="git-diff-gutter git-diff-gutter-old">{row.oldNo ?? ''}</span>
              <span className="git-diff-gutter git-diff-gutter-new">{row.newNo ?? ''}</span>
              <span className="git-diff-sign">{row.sign}</span>
              <span className="git-diff-code">
                {row.spans
                  ? row.spans.map((sp, sIdx) =>
                      sp.highlight ? (
                        <mark
                          key={sIdx}
                          className={row.kind === 'add' ? 'git-diff-word-add' : 'git-diff-word-del'}
                        >
                          {sp.text}
                        </mark>
                      ) : (
                        <span key={sIdx}>{sp.text}</span>
                      ),
                    )
                  : row.text}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
