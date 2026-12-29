import type { ReactNode } from 'react';
import type { OfficeMember } from '../api/types';

type MemberSummary = Pick<OfficeMember, 'id' | 'name' | 'short' | 'avatarUrl' | 'online'>;

interface SidebarMemberListProps<T extends MemberSummary> {
  members: T[];
  selectedId: OfficeMember['id'] | null;
  onSelect: (id: OfficeMember['id'] | null) => void;
  renderTrailing?: (member: T) => ReactNode;
}

export function SidebarMemberList<T extends MemberSummary>({
  members,
  selectedId,
  onSelect,
  renderTrailing,
}: SidebarMemberListProps<T>) {
  return (
    <div className="sidebar-member-list" aria-label="成员列表">
      {members.map((member) => {
        const selected = selectedId === member.id;
        return (
          <button
            type="button"
            key={member.id}
            className={selected ? 'nav-item-btn sidebar-member-row active' : 'nav-item-btn sidebar-member-row'}
            aria-pressed={selected}
            onClick={() => onSelect(selected ? null : member.id)}
          >
            <span className="sidebar-member-name">
              <span className="sidebar-member-avatar" aria-hidden="true">
                {member.avatarUrl ? <img src={member.avatarUrl} alt="" /> : member.short}
              </span>
              <span>{member.name}</span>
            </span>
            {renderTrailing ? (
              renderTrailing(member)
            ) : (
              <span
                className={member.online ? 'status-dot online' : 'status-dot'}
                role="img"
                aria-label={member.online ? '在线' : '离线'}
              />
            )}
          </button>
        );
      })}
    </div>
  );
}
