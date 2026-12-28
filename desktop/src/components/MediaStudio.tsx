import { useState } from 'react';
import { ArrowUpRight, Clapperboard, Plus, Check, Clock3, ClipboardList, Trash2, UserCheck, RefreshCw } from 'lucide-react';
import type { OfficeMember } from '../api/types';
import { MemberSelect } from './UcGlassSelect';
import type { Platform } from './MediaBrowser';
import type { CreationStage, CreationTask, MediaUnsupported } from '../api/client';
import { OriginNote, Unwired } from './MediaWorkspace';

type Approval = { id: string; member: string; summary: string; action: string };

const stages: Record<CreationStage, string> = {
  planned: '计划（未批准）',
  'uc-approved': 'UC 已批准',
  'upload-precheck': '待平台预审',
  submitted: '正式提交（未发布）',
  reviewing: '平台审核中',
  approved: '审核通过（未发布）',
  returned: '退回',
  rejected: '拒绝',
};
const stageOrder: CreationStage[] = ['planned', 'uc-approved', 'upload-precheck', 'submitted', 'reviewing', 'approved', 'returned', 'rejected'];
export function Studio({
  p,
  tasks,
  members,
  busy,
  unwired,
  origin,
  open,
  approvals,
  review,
  create,
  approve,
  submit,
  mode,
  sync,
  remove,
}: {
  p: Platform;
  tasks: CreationTask[];
  members: OfficeMember[];
  busy: boolean;
  unwired?: MediaUnsupported;
  origin?: Record<string, unknown>;
  open: () => void;
  approvals: Approval[];
  review: () => void;
  create: (title: string, type: string, member: string) => Promise<boolean>;
  approve: (id: string, allow: boolean) => void;
  submit: (id: string) => void;
  mode?: 'disabled' | 'synthetic' | 'real';
  sync: (id: string, workId?: string) => void;
  remove: (id: string) => void;
}) {
  const [filter, choose] = useState('全部');
  const [edit, set] = useState<{ id?: string; title: string; type: string; member: string }>();
  const [workIds, setWorkIds] = useState<Record<string,string>>({});
  const [removeId, ask] = useState('');
  const kinds = p === 'bili' ? ['视频', '动态', '专栏'] : ['视频', '图文', '全景视频', '文章'];
  const label = (id?: string | null) => (id ? members.find((m) => m.id === id)?.name || '成员已失效' : '未指定');
  const visible = filter === '全部' ? tasks : tasks.filter((t) => t.member === filter);
  return (
    <article className="mw-studio" data-site={p}>
      <div className="mw-launch">
        <div className="mw-studio-icon">
          <Clapperboard />
        </div>
        <div className="mw-grow">
          <h2>{p === 'bili' ? '哔哩哔哩创作中心' : '抖音创作者中心'}</h2>
          <span>{kinds.join('　·　')}</span>
        </div>
        <button className="mw-primary" disabled={busy} onClick={open}>
          打开创作中心
          <ArrowUpRight />
        </button>
      </div>
      {approvals.length > 0 && (
        <section>
          <h3>
            <UserCheck /> UC 待审批 · {approvals.length}
          </h3>
          {approvals.map((a) => (
            <div className="mw-row" key={a.id}>
              {label(a.member)} · {a.summary || a.action}
              <button onClick={review}>查看审批</button>
            </div>
          ))}
        </section>
      )}
      <div className="mw-line">
        <h2>投稿任务</h2>
        {unwired ? <Unwired name="/api/creation/tasks" /> : <span className="mw-status">UC 本地记录</span>}
        <span className="mw-grow" />
        <MemberSelect
          ariaLabel="筛选成员"
          placeholder="全部成员"
          value={filter === '全部' ? '' : filter}
          members={members}
          onChange={(v) => choose(v || '全部')}
        />
        <button
          className="mw-primary"
          disabled={busy || !!unwired || !!edit}
          onClick={() => set({ title: '', type: kinds[0], member: filter === '全部' ? '' : filter })}
        >
          <Plus />
          新建计划
        </button>
      </div>
      <p className="mw-status">UC 批准后，在创作中心上传并核对标题。选中文件不代表上传完成，提交和审核结果以平台记录为准。</p>
      <OriginNote data={origin} />
      {unwired && <div className="mw-status">{unwired.error}</div>}
      {edit && (
        <form
          className="mw-task enter-swap"
          onSubmit={async (e) => {
            e.preventDefault();
            if (busy || unwired || !edit.title.trim()) return;
            if (!(await create(edit.title.trim(), edit.type, edit.member))) return;
            set(undefined);
            choose('全部');
          }}
        >
          <input
            autoFocus disabled={busy}
            aria-label="任务名称"
            placeholder="任务名称"
            maxLength={100}
            value={edit.title}
            onChange={(e) => set({ ...edit, title: e.target.value })}
          />
          <div className="mw-line">
            <div className="mw-seg">
              {kinds.map((type) => (
                <button
                  type="button"
                  key={type}
                  aria-pressed={edit.type === type}
                  onClick={() => set({ ...edit, type })}
                >
                  {type}
                </button>
              ))}
            </div>
            <MemberSelect
              ariaLabel="负责成员"
              members={members}
              value={edit.member}
              onChange={(member) => set({ ...edit, member })}
            />
            <span className="mw-grow" />
            <button type="button" onClick={() => set(undefined)}>
              取消
            </button>
            <button disabled={!edit.title.trim() || busy || !!unwired} className="mw-primary">
              <Check />
              保存计划
            </button>
          </div>
        </form>
      )}
      {!unwired && !edit && !visible.length && (
        <div className="mw-empty">
          <ClipboardList />
          {filter === '全部' ? '暂无投稿任务' : '该成员暂无投稿任务'}
        </div>
      )}
      {visible.map((t) => {
        const unknown = t.resultCode === 'platform-receipt-unknown';
        return (
          <div key={t.id} className="mw-row mw-creation">
            <span className="mw-status">
              <Clock3 />
              {['submitted', 'reviewing', 'approved', 'returned', 'rejected'].includes(t.stage) && '本地记录（未核实） · '}
              {unknown ? '提交结果待核对' : stages[t.stage] ?? t.stage}
            </span>
            <strong className="mw-grow" title={t.note || ''}>{t.title}</strong>
            <span>{t.type} · {label(t.member)}</span>
            {t.returnReason && <span className="mw-error-line">退回：{t.returnReason}</span>}
            {unknown ? (
              <span className="mw-receipt-warning" role="status">请在原账号创作中心核实，请勿重复提交</span>
            ) : t.resultCode && (
              <span className="mw-status">
                {t.resultCode === 'owner-changed-reapproval-required' ? '账号已变更，请重新审批' : '结果：' + t.resultCode}
              </span>
            )}
            {removeId === t.id ? (
              <>
                {unknown && <strong>移除本地记录不会撤回已发出的投稿。</strong>}
                <button disabled={busy} onClick={() => ask('')}>取消</button>
                <button disabled={busy} onClick={() => { remove(t.id); ask(''); }}>确认移除</button>
              </>
            ) : (
              <>
                {t.stage === 'planned' && !unknown && (
                  <>
                    <button disabled={busy} onClick={() => approve(t.id, true)}>UC 批准</button>
                    <button disabled={busy} onClick={() => approve(t.id, false)}>拒绝计划</button>
                  </>
                )}
                {t.stage === 'uc-approved' && !unknown && (
                  <button disabled={busy} onClick={() => submit(t.id)}>标记待预审</button>
                )}
                {(t.stage === 'returned' || t.stage === 'rejected') && (
                  <span className="mw-status">需重新整理后新建计划（再次走 UC 批准）</span>
                )}
                {mode && mode !== 'disabled' && stageOrder.includes(t.stage) && t.stage !== 'planned' && t.stage !== 'uc-approved' && (
                  <>
                  {mode === 'real' && <input aria-label="平台作品 ID" placeholder="平台作品 ID" disabled={busy}
                    value={workIds[t.id] ?? ''} onChange={e => setWorkIds({...workIds, [t.id]:e.target.value.trim()})} />}
                  <button disabled={busy} title="作品 ID 和标题均匹配才更新。留空只匹配 UC 任务号，不标记发布。" onClick={() => sync(t.id, workIds[t.id])}>
                    <RefreshCw />
                    {mode === 'synthetic' ? '回读模拟审核' : '核对页面审核'}
                  </button></>
                )}
                <button title="移除任务" disabled={busy} onClick={() => ask(t.id)}>
                  <Trash2 />
                </button>
              </>
            )}
          </div>
        );
      })}
      <div className="mw-row">
        <strong>平台审核与发布记录</strong>
        <button disabled={busy} onClick={open}>
          前往平台查看
          <ArrowUpRight />
        </button>
      </div>
    </article>
  );
}
