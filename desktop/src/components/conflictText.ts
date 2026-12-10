/**
 * 冲突文件的**整份文本**解析与回写（纯函数，不碰 DOM、不碰后端）。
 *
 * 为什么需要这套：后端 `merge_resolve(choice:'manual')` 是**整份写文件**，
 * 所以前端必须自己拼出「含未冲突行的完整文件」再交回去。
 * 2026-12-10 复审抓到的真问题：旧实现只把各个冲突块拼起来交上去，
 * 未冲突行（包括文件头、中间无关代码）**全丢了**。
 *
 * 口径：
 *   · 按 git 冲突标记（`<<<<<<<` / `|||||||` / `=======` / `>>>>>>>`）切段，
 *     普通文本原样保留；
 *   · 每段冲突独立选 A / 选 B / 自己改；
 *   · 行尾跟随原文件（CRLF 文件不会被改写成 LF）。
 */

export type ConflictSegment =
  | { kind: 'text'; text: string }
  | {
      kind: 'hunk';
      index: number;
      /** 本分支（ours）那一段的原文，不含尾换行 */
      ours: string;
      /** 对方分支（theirs）那一段的原文，不含尾换行 */
      theirs: string;
      /** `<<<<<<< HEAD` 里的标签 */
      oursLabel: string;
      /** `>>>>>>> feat` 里的标签 */
      theirsLabel: string;
      /** 这段冲突在原文里用的行尾（CRLF / LF）；文件末尾无尾换行时是空串 */
      eol: string;
    };

const OUR_MARK = /(^|\r?\n)<<<<<<<([^\r\n]*)\r?\n/;
// ⚠️ 三个标记都允许出现在**文本开头**（`^`）：一方把整段删掉时，
//    `<<<<<<<` 后紧跟 `=======`、`=======` 后紧跟 `>>>>>>>`，前面没有换行可吃。
const SEP_MARK = /(^|\r?\n)=======\r?\n/;
const BASE_MARK = /(^|\r?\n)\|\|\|\|\|\|\|[^\r\n]*\r?\n/;
const THEIR_MARK = /(^|\r?\n)>>>>>>>([^\r\n]*)(\r?\n)?/;

/**
 * 把整份文件文本切成「普通文本段 + 冲突段」。
 *
 * 拼接规则：`segments` 顺序拼起来（见 `applyConflictChoices`）就能还原完整文件。
 */
export function splitConflictText(content: string): {
  segments: ConflictSegment[];
  hunkCount: number;
} {
  const segments: ConflictSegment[] = [];
  let rest = content;
  let idx = 0;

  for (;;) {
    const m = OUR_MARK.exec(rest);
    if (!m) {
      if (rest.length > 0) segments.push({ kind: 'text', text: rest });
      break;
    }
    const lead = m[1] ?? '';
    // 一个都不消费的前导位置：把前导换行留给前一坨文本，冲突段自己不占换行
    const before = rest.slice(0, m.index + lead.length);
    if (before.length > 0) segments.push({ kind: 'text', text: before });

    const afterOurLine = rest.slice(m.index + m[0].length);
    const sep = SEP_MARK.exec(afterOurLine);
    if (!sep) {
      // 解析不下去就当普通文本，别把文件改坏（从 `<<<<<<<` 行起点原样保留）
      segments.push({ kind: 'text', text: rest.slice(m.index + lead.length) });
      break;
    }
    const sepLead = sep[1] ?? '';
    const afterSep = afterOurLine.slice(sep.index + sep[0].length);
    const their = THEIR_MARK.exec(afterSep);
    if (!their) {
      segments.push({ kind: 'text', text: rest.slice(m.index + lead.length) });
      break;
    }
    const oursRaw = afterOurLine.slice(0, sep.index);
    const theirsRaw = afterSep.slice(0, their.index);
    // diff3 风格会多一段 `||||||| base`，丢弃 base 段（只留 ours）
    const base = BASE_MARK.exec(oursRaw);
    const ours = base ? oursRaw.slice(0, base.index) : oursRaw;

    // 每段冲突用的行尾：各自后面那个换行（都为空时才退 LF）
    const sepEol = sepLead !== '' ? sepLead : '\n';
    const afterTheir = afterSep.slice(their.index + their[0].length);
    const trailEol = their[3] ?? '';
    // ⚠️ 补不补尾换行：后面还有内容、或者 `>>>>>>>` 行后本来就有换行 ⇒ 补；
    //    冲突块是文件最后一行且原文末尾没换行 ⇒ 不补（否则凭空多一个空行）。
    const eol = afterTheir.length > 0 || trailEol !== '' ? sepEol : '';

    segments.push({
      kind: 'hunk',
      index: idx,
      ours,
      theirs: theirsRaw,
      oursLabel: (m[2] ?? '').trim(),
      theirsLabel: (their[2] ?? '').trim(),
      eol,
    });
    idx += 1;

    rest = afterTheir;
  }

  return { segments, hunkCount: idx };
}

/**
 * 按选择拼回**完整文件**（普通文本原样保留，冲突段换成选中的内容）。
 *
 * @param choices    每段的 `ours` / `theirs` / `manual`
 * @param manualText 选 `manual` 时的正文
 */
export function applyConflictChoices(
  segments: ConflictSegment[],
  choices: Record<number, 'ours' | 'theirs' | 'manual'>,
  manualText: Record<number, string> = {},
): string {
  let out = '';
  for (const seg of segments) {
    if (seg.kind === 'text') {
      out += seg.text;
      continue;
    }
    const c = choices[seg.index];
    if (c === 'theirs') {
      out += seg.theirs.length > 0 ? seg.theirs + seg.eol : '';
    } else if (c === 'manual') {
      // 用户手写的内容：先去掉自带尾换行（否则会多一个空行），行尾统一成这段冲突的
      const body = (manualText[seg.index] ?? '').replace(/\r?\n+$/, '');
      out += body.length > 0 ? body.replace(/\r?\n/g, seg.eol === '\r\n' ? '\r\n' : '\n') + seg.eol : '';
    } else {
      // 默认按 ours（不选就是本分支），保证「没动过的段」还原成原文件
      out += seg.ours.length > 0 ? seg.ours + seg.eol : '';
    }
  }
  return out;
}

/** 还有哪几段没选（UI 用来禁用「解决」按钮）。 */
export function unchosenHunks(
  segments: ConflictSegment[],
  choices: Record<number, 'ours' | 'theirs' | 'manual'>,
): number[] {
  const miss: number[] = [];
  for (const seg of segments) {
    if (seg.kind === 'hunk' && choices[seg.index] === undefined) miss.push(seg.index);
  }
  return miss;
}
