import type {
  OfficeV2ArchiveMessagesQuery,
  OfficeV2ArchiveMessagesResponse,
  OfficeV2DeliveriesResponse,
  OfficeV2EventsTicketResponse,
  OfficeV2HandoverRequest,
  OfficeV2HandoverResponse,
  OfficeV2MarkReadRequest,
  OfficeV2MarkReadResponse,
  OfficeV2MemberResponse,
  OfficeV2MessageResponse,
  OfficeV2MessagesPageQuery,
  OfficeV2MessagesPageResponse,
  OfficeV2MemberKind,
  OfficeV2WakeMode,
  OfficeV2RegisterWorkspaceRequest,
  OfficeV2RegisterWorkspaceResponse,
  OfficeV2RoomMembersResponse,
  OfficeV2RoomsResponse,
  OfficeV2SendMessageRequest,
  OfficeV2SendMessageResponse,
  OfficeV2UpsertMemberRequest,
  OfficeV2WorkspacesResponse,
} from './types';
import { requestBackend, type ProxyResponse } from './clientTransport';

export async function fetchOfficeV2Workspaces(): Promise<ProxyResponse<OfficeV2WorkspacesResponse>> {
  return requestBackend<OfficeV2WorkspacesResponse>('office', '/api/v2/workspaces', {
    withInternalToken: true,
  });
}

export async function registerOfficeV2Workspace(
  payload: OfficeV2RegisterWorkspaceRequest,
): Promise<ProxyResponse<OfficeV2RegisterWorkspaceResponse>> {
  return requestBackend<OfficeV2RegisterWorkspaceResponse>('office', '/api/v2/workspaces', {
    method: 'POST',
    body: payload,
    withInternalToken: true,
  });
}

export async function fetchOfficeV2Rooms(
  includeArchived = false,
): Promise<ProxyResponse<OfficeV2RoomsResponse>> {
  const qs = includeArchived ? '?include_archived=true' : '';
  return requestBackend<OfficeV2RoomsResponse>('office', `/api/v2/rooms${qs}`, {
    withInternalToken: true,
  });
}

/**
 * 归档房间（lobby 返 403 `OFFICE_LOBBY_PROTECTED`）。
 */
export async function archiveOfficeV2Room(
  roomId: string,
): Promise<ProxyResponse<{ ok: boolean; code?: string; message?: string }>> {
  return requestBackend('office', `/api/v2/rooms/${encodeURIComponent(roomId)}/archive`, {
    method: 'POST',
    withInternalToken: true,
  });
}

export async function fetchOfficeV2RoomMembers(
  roomId: string,
): Promise<ProxyResponse<OfficeV2RoomMembersResponse>> {
  return requestBackend<OfficeV2RoomMembersResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members`,
    { withInternalToken: true },
  );
}

export async function upsertOfficeV2RoomMember(
  roomId: string,
  payload: OfficeV2UpsertMemberRequest,
): Promise<ProxyResponse<OfficeV2MemberResponse>> {
  return requestBackend<OfficeV2MemberResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

/**
 * 向控制面补登记已核验的本地真实宿主会话（路由：`POST /sessions`）。
 */
export async function registerControlSession(payload: {
  agentId: string;
  sessionId: string;
  workspace?: string;
  host?: string;
}): Promise<ProxyResponse<{ ok?: boolean; error?: string; message?: string }>> {
  return requestBackend<{ ok?: boolean; error?: string; message?: string }>('control', '/sessions', {
    method: 'POST',
    body: payload,
    withInternalToken: true,
  });
}

/**
 * 原子“首次入房 + CAS 绑定会话”（路由：`POST /api/v2/rooms/:id/members/:agent_id/bind`）。
 * 新成员入房与绑定要么一起成功、要么都不发生（失败不留成员记录）；
 * 已存在成员保留原 `kind`/`wake_mode`（静音仍是静音），只在 CAS 守卫匹配时更换会话。
 */
export async function bindOfficeV2RoomMember(
  roomId: string,
  agentId: string,
  payload: {
    kind: OfficeV2MemberKind;
    wake_mode?: OfficeV2WakeMode;
    expected_old_session?: string;
    new_session_id: string;
  },
): Promise<ProxyResponse<OfficeV2MemberResponse>> {
  return requestBackend<OfficeV2MemberResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members/${encodeURIComponent(agentId)}/bind`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

/**
 * 移除房间成员（路由：`DELETE /api/v2/rooms/:id/members/:agent_id`）。
 * 按房间与 `agent_id` 移除对应成员槽位。
 */
export async function removeOfficeV2RoomMember(
  roomId: string,
  agentId: string,
): Promise<ProxyResponse<{ ok: boolean; code?: string; message?: string }>> {
  return requestBackend(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members/${encodeURIComponent(agentId)}`,
    {
      method: 'DELETE',
      withInternalToken: true,
    },
  );
}

/**
 * 会话交接 CAS 流程：`action` 为 `'begin' | 'finish' | 'cancel' | 'recover'`。
 * 注：后端 HTTP action 字符串为 `'recover'`（不是 `'recover_stale_handover'`）。
 */
export async function officeV2RoomHandover(
  roomId: string,
  payload: OfficeV2HandoverRequest,
): Promise<ProxyResponse<OfficeV2HandoverResponse>> {
  return requestBackend<OfficeV2HandoverResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/handover`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2RoomMessages(
  roomId: string,
  query?: OfficeV2MessagesPageQuery,
): Promise<ProxyResponse<OfficeV2MessagesPageResponse>> {
  const qs = new URLSearchParams();
  if (query?.after_cursor !== undefined) qs.set('after_cursor', String(query.after_cursor));
  if (query?.before_cursor !== undefined) qs.set('before_cursor', String(query.before_cursor));
  if (query?.limit !== undefined) qs.set('limit', String(query.limit));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  return requestBackend<OfficeV2MessagesPageResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/messages${suffix}`,
    { withInternalToken: true },
  );
}

export async function sendOfficeV2RoomMessage(
  roomId: string,
  payload: OfficeV2SendMessageRequest,
): Promise<ProxyResponse<OfficeV2SendMessageResponse>> {
  return requestBackend<OfficeV2SendMessageResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/messages`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function markOfficeV2RoomRead(
  roomId: string,
  payload: OfficeV2MarkReadRequest,
): Promise<ProxyResponse<OfficeV2MarkReadResponse>> {
  return requestBackend<OfficeV2MarkReadResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/read`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2Message(
  msgId: string,
): Promise<ProxyResponse<OfficeV2MessageResponse>> {
  return requestBackend<OfficeV2MessageResponse>(
    'office',
    `/api/v2/messages/${encodeURIComponent(msgId)}`,
    { withInternalToken: true },
  );
}

export async function fetchOfficeV2MessageDeliveries(
  msgId: string,
): Promise<ProxyResponse<OfficeV2DeliveriesResponse>> {
  return requestBackend<OfficeV2DeliveriesResponse>(
    'office',
    `/api/v2/messages/${encodeURIComponent(msgId)}/deliveries`,
    { withInternalToken: true },
  );
}

export async function recheckOfficeV2Delivery(
  deliveryId: string,
): Promise<ProxyResponse<{ ok: boolean; changed?: boolean; delivery?: import('./types').OfficeV2Delivery }>> {
  return requestBackend(
    'office',
    `/api/v2/deliveries/${encodeURIComponent(deliveryId)}/recheck`,
    {
      method: 'POST',
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2ArchiveMessages(
  query?: OfficeV2ArchiveMessagesQuery,
): Promise<ProxyResponse<OfficeV2ArchiveMessagesResponse>> {
  const qs = new URLSearchParams();
  if (query?.seq !== undefined) qs.set('seq', String(query.seq));
  if (query?.msg_id !== undefined) qs.set('msg_id', query.msg_id);
  if (query?.after_seq !== undefined) qs.set('after_seq', String(query.after_seq));
  if (query?.limit !== undefined) qs.set('limit', String(query.limit));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  return requestBackend<OfficeV2ArchiveMessagesResponse>(
    'office',
    `/api/v2/archive/messages${suffix}`,
    { withInternalToken: true },
  );
}

/**

 * 申请短期 SSE 票据（`POST /api/v2/events/ticket`，通过 `x-console-internal` 鉴权）。
 * 绝不要把长期内部 token 放进 EventSource URL；拿不到票据时调用方应降级到无票据 URL 或 4s 轮询。
 */
export async function fetchOfficeV2EventsTicket(): Promise<ProxyResponse<OfficeV2EventsTicketResponse>> {
  return requestBackend<OfficeV2EventsTicketResponse>('office', '/api/v2/events/ticket', {
    method: 'POST',
    withInternalToken: true,
  });
}
