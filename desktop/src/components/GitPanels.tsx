// Public Git panel entry points. Implementations live under ./git by workflow.
export { splitPatchByFile, gitErrorText } from './git/gitPanelUtils';
export type { PanelActor } from './git/GitPanelShared';
export { GitModal } from './git/GitPanelShared';
export { CreateTagModal, CommitDetailDrawer, InlinePush } from './git/GitCommitDetails';
export { UncommittedDrawer, ConflictDrawer } from './git/GitWorkingDrawers';
export { MergeConfirmModal, MergeIntoCommitModal, CompareCommitsModal, MergeToModal } from './git/GitMergePanels';
export { BranchCreateModal, SyncDrawer, RollbackModal } from './git/GitSyncPanels';
