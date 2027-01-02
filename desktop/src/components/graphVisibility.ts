import type { GraphMemoryNode } from '../api/types';

// Filtering is a visual mask over the authoritative all-library projection.
// It never selects a different source dataset or changes coordinate/edge arrays.
export type ScopedGraphNode = GraphMemoryNode & { member?: string; workspace?: string; sourceAuthor?: string };
export type GraphVisibility = { workspace: string | null; showSunk: boolean };
export function isColdGraphNode(node: Pick<GraphMemoryNode, "tier">): boolean {
  return node.tier === "cold";
}
export function nodeVisible(node: ScopedGraphNode, filter: GraphVisibility): boolean {
  return (filter.workspace === null || (node.workspace ?? '') === filter.workspace) &&
    (filter.showSunk || !isColdGraphNode(node));
}
export function graphVisibleIds(nodes: readonly ScopedGraphNode[], filter: GraphVisibility): ReadonlySet<number> {
  return new Set(nodes.filter(n => nodeVisible(n, filter)).map(n => n.id));
}
export function graphScopeOptions(nodes: readonly ScopedGraphNode[], field: 'workspace'): string[] {
  return [...new Set(nodes.map(n => n[field] ?? ''))].sort((a,b) => a.localeCompare(b));
}
export function graphSearchText(node: ScopedGraphNode): string[] {
  return [node.displayId ?? '', node.title, node.category, node.markdown ?? '', node.member ?? '', node.workspace ?? '', node.sourceAuthor ?? ''].map(v => v.toLowerCase());
}
