import { useState } from 'react';
import { Plus, ShieldCheck, UserRound, Trash2, Pencil, Check } from 'lucide-react';
import type { Platform } from './MediaBrowser';
import { Unwired } from './MediaWorkspace';

/** 本机手动绑定私人账号的稳定 ID，允许与运营号不同。 */
export function Owners({
  platform,
  ownerUids,
  label,
  bind,
  busy,
  unwired,
}: {
  platform: Platform;
  ownerUids: string[];
  label: string;
  bind: (ids: string[]) => Promise<boolean>;
  busy: boolean;
  unwired?: boolean;
}) {
  const [text, input] = useState('');
  const [editing, edit] = useState('');
  const [error, fail] = useState('');
  const [notice, setNotice] = useState('');
  const [confirm, ask] = useState('');
  const ownerLabel = label || '用户';
  const list = ownerUids;
  const unit = platform === 'bili' ? 'B 站 UID' : '抖音号 / 稳定 ID';
  const locked = busy || unwired;
  async function save(items: string[]) {
    if (!(await bind(items))) {
      fail('绑定未保存，请核对账号列表后重试');
      return false;
    }
    input('');
    edit('');
    ask('');
    fail('');
    setNotice('');
    return true;
  }
  async function add() {
    if (locked) return;
    const candidate = text.trim();
    if (/[，,;；\s]/.test(candidate)) return fail('每次绑定一个账号');
    // B 站：纯数字 UID（1..20 位、不以 0 开头）；抖音：字母数字/下划线/连字符（sec_uid 或数字 UID，≤200），与后端 valid_owner_id_for 对齐。
    const validId = platform === 'bili' ? /^[1-9][0-9]{0,19}$/.test(candidate) : /^[A-Za-z0-9_-]{1,200}$/.test(candidate);
    if (!candidate || !validId)
      return fail(
        platform === 'bili'
          ? `${unit} 必须是 1..20 位不以 0 开头的平台稳定数字 ID`
          : `${unit} 必须是平台稳定账号 ID（字母数字/下划线/连字符，≤200 位）`,
      );
    if (list.includes(candidate)) return fail('该账号已在本人绑定列表中');
    if (editing && !list.includes(editing)) return fail('待编辑账号不在列表中');
    fail('');
    setNotice('');
    try {
      const next = [...list.filter((x) => x !== editing), candidate];
      if (!(await save(next))) return;
      setNotice('已保存本人账号');
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e));
    }
  }
  return (
    <section className="mw-owner">
      <p className="mw-status">本人称呼：{ownerLabel} · 填写你的个人 {unit}（可绑定多个，不必与当前浏览器登录的运营号相同），只认平台稳定 ID，不凭昵称。</p>
      {unwired && <div className="mw-row"><strong>账号绑定</strong><Unwired name="owner/bind" /></div>}
      <form
        className="mw-line"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input
          className="mw-grow"
          aria-label={unit}
          disabled={locked}
          value={text}
          onChange={(e) => {
            input(e.target.value);
            setNotice('');
            fail('');
          }}
          placeholder={`输入你的个人${unit}`}
        />
        {editing && (
          <button
            type="button" disabled={locked}
            onClick={() => {
              edit('');
              input('');
              fail('');
            }}
          >
            取消
          </button>
        )}
        <button className="mw-primary" disabled={!text.trim() || locked}>
          {editing ? <Check /> : <Plus />}
          {editing ? '保存修改' : '添加本人账号'}
        </button>
      </form>
      {error && <div role="alert">{error}</div>}
      {notice && <div className="mw-status">{notice}</div>}
      {!list.length && <div className="mw-empty">尚未绑定本人账号</div>}
      {list.map((id) => (
        <div className="mw-row" key={id}>
          <ShieldCheck />
          <strong className="mw-grow" title={id}>
            {id}
          </strong>
          <span className="mw-bound">本人 · 已绑定</span>
          {confirm === id ? (
            <>
              <strong>确认移除该绑定？将作废对应旧待发与审批</strong>
              <button disabled={locked} onClick={() => ask('')}>取消</button>
              <button
                disabled={locked}
                onClick={() => {
                  void save(list.filter((x) => x !== id)).catch((e) => fail(String(e)));
                }}
              >
                确认移除
              </button>
            </>
          ) : (
            <>
              <button
                title={'编辑 ' + id}
                disabled={locked}
                onClick={() => {
                  edit(id);
                  input(id);
                  fail('');
                }}
              >
                <Pencil />
              </button>
              <button title={'移除 ' + id} disabled={locked} onClick={() => ask(id)}>
                <Trash2 />
              </button>
            </>
          )}
        </div>
      ))}
      <div className="mw-row">
        <span className="mw-status">按你填写的稳定 ID 认定本人，平台不会核验归属。本人私信不占普通额度，请仔细核对 ID。</span>
        <UserRound />
      </div>
    </section>
  );
}
