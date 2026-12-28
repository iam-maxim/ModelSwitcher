import type { AgentInfo } from "../api";

/** Agent 页与 MCP/Skills 共用的展示顺序：已安装优先，其次已启用，最后按名称排序。 */
export function sortAgentsForDisplay(agents: AgentInfo[]): AgentInfo[] {
  return [...agents].sort(
    (a, b) =>
      Number(b.installed) - Number(a.installed) ||
      Number(b.enabled) - Number(a.enabled) ||
      a.name.toLowerCase().localeCompare(b.name.toLowerCase()),
  );
}
