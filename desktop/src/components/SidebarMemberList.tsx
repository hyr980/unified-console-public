import type { OfficeMember } from '../api/types';

interface SidebarMemberListProps {
  members: OfficeMember[];
  selectedId: OfficeMember['id'] | null;
  onSelect: (id: OfficeMember['id'] | null) => void;
}

export function SidebarMemberList({ members, selectedId, onSelect }: SidebarMemberListProps) {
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
            <span
              className={member.online ? 'status-dot online' : 'status-dot'}
              role="img"
              aria-label={member.online ? '在线' : '离线'}
            />
          </button>
        );
      })}
    </div>
  );
}
