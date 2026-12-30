import {
  bindLocalOfficeSessionWithRecovery,
  canAutoRegisterLocalCandidate,
  extractOfficeErrorMessage,
} from './officeSessionBind.ts';
import type { ProxyResponse } from '../api/client';
import type { OfficeV2MemberResponse } from '../api/types';

let passed = 0;
let failed = 0;

function assert(cond: boolean, label: string) {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${label}`);
  } else {
    failed += 1;
    console.error(`  FAIL ${label}`);
  }
}

function makeErr(status: number, code: string, message: string): ProxyResponse<OfficeV2MemberResponse> {
  return {
    ok: false,
    status,
    data: { ok: false, code, message } as unknown as OfficeV2MemberResponse,
    text: JSON.stringify({ ok: false, code, message }),
    error: message,
  };
}

function makeOk(): ProxyResponse<OfficeV2MemberResponse> {
  return {
    ok: true,
    status: 200,
    data: { ok: true } as unknown as OfficeV2MemberResponse,
    text: '{"ok":true}',
    error: null,
  };
}

async function run() {
  console.log('场景1：本地真实会话未登记 → 自动补登记 + 沿用原 expectedOldSession 重试一次成功');
  {
    const bindCalls: Array<{ expected_old_session: string; new_session_id: string }> = [];
    const regCalls: Array<{ agentId: string; sessionId: string; workspace: string }> = [];
    let attempt = 0;
    const res = await bindLocalOfficeSessionWithRecovery({
      roomId: 'room_1',
      agentId: 'codex',
      expectedOldSession: 'old-sess-1',
      candidate: {
        agentId: 'codex',
        sessionId: 'new-sess-2',
        workspacePath: 'D:\\unified-console-public',
        source: 'codex-sqlite',
      },
      isStillActiveRoom: () => true,
      bindMember: async (p) => {
        bindCalls.push({ expected_old_session: p.expected_old_session, new_session_id: p.new_session_id });
        attempt += 1;
        return attempt === 1
          ? makeErr(404, 'OFFICE_SESSION_UNREGISTERED', 'session `new-sess-2` is not registered in control store')
          : makeOk();
      },
      registerSession: async (p) => {
        regCalls.push(p);
        return { ok: true, status: 200, data: { ok: true }, text: '{"ok":true}', error: null };
      },
    });
    assert(res.ok && res.recovered === true, '补登记后重试绑定成功');
    assert(regCalls.length === 1 && regCalls[0].workspace === 'D:\\unified-console-public', '补登记带上正确宿主与工作区');
    assert(bindCalls.length === 2 && bindCalls[1].expected_old_session === 'old-sess-1', '重试严格沿用原 expectedOldSession');
  }

  console.log('场景2：无法核验工作区或远端来源 → 拒绝补登记并给明确提示');
  {
    let regCalled = false;
    const res = await bindLocalOfficeSessionWithRecovery({
      roomId: 'room_1',
      agentId: 'codex',
      expectedOldSession: 'old-sess-1',
      candidate: {
        agentId: 'codex',
        sessionId: 'new-sess-2',
        workspacePath: '',
        source: 'codex-sqlite',
      },
      isStillActiveRoom: () => true,
      bindMember: async () => makeErr(404, 'OFFICE_SESSION_UNREGISTERED', 'not registered'),
      registerSession: async () => {
        regCalled = true;
        return { ok: true, status: 200, data: { ok: true }, text: null, error: null };
      },
    });
    assert(!res.ok && !regCalled, '缺工作区时绝不盲目补登记');
    assert(!res.ok && res.message.includes('无法核验'), '给出明确错误提示');
    assert(
      !canAutoRegisterLocalCandidate({
        agentId: 'gemini',
        sessionId: 'remote:gemini',
        workspacePath: 'D:\\ws',
        source: 'remote',
      }),
      '远端会话不允许自动补登记',
    );
  }

  console.log('场景3：切房中断防并发覆盖');
  {
    let active = true;
    let bindCalls = 0;
    const res = await bindLocalOfficeSessionWithRecovery({
      roomId: 'room_1',
      agentId: 'antigravity',
      expectedOldSession: 'old-1',
      candidate: {
        agentId: 'antigravity',
        sessionId: 'new-2',
        workspacePath: 'D:\\unified-console-public',
        source: 'antigravity',
      },
      isStillActiveRoom: () => active,
      bindMember: async () => {
        bindCalls += 1;
        return makeErr(404, 'OFFICE_SESSION_UNREGISTERED', 'not registered');
      },
      registerSession: async () => {
        active = false; // 模拟补登记期间用户切了房间
        return { ok: true, status: 200, data: { ok: true }, text: null, error: null };
      },
    });
    assert(!res.ok && res.aborted === true && bindCalls === 1, '切房后立即中止，不再发起二次绑定');
  }

  console.log('场景4：工作区不匹配或 CAS 冲突原样透传（不绕过校验）');
  {
    let regCalled = false;
    const errRes = makeErr(409, 'OFFICE_REPLY_ROOM_MISMATCH', 'session workspace does not match room workspace');
    assert(extractOfficeErrorMessage(errRes).includes('does not match'), '正确提取 V2ApiError.message');
    const res = await bindLocalOfficeSessionWithRecovery({
      roomId: 'room_1',
      agentId: 'codex',
      expectedOldSession: 'old-1',
      candidate: {
        agentId: 'codex',
        sessionId: 'wrong-ws-sess',
        workspacePath: 'D:\\other-repo',
        source: 'codex',
      },
      isStillActiveRoom: () => true,
      bindMember: async () => errRes,
      registerSession: async () => {
        regCalled = true;
        return { ok: true, status: 200, data: { ok: true }, text: null, error: null };
      },
    });
    assert(!res.ok && !regCalled && res.code === 'OFFICE_REPLY_ROOM_MISMATCH', '409 工作区冲突原样透传，不绕过');
  }

  console.log(`\n${passed} passed / ${failed} failed`);
  if (failed > 0) throw new Error(`${failed} assertions failed`);
}

void run();
