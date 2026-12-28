export type AgentSidebarCollapsedGroups = {
  enabled: boolean;
  disabled: boolean;
  uninstalled: boolean;
};

export const DEFAULT_AGENT_SIDEBAR_COLLAPSED_GROUPS: AgentSidebarCollapsedGroups = {
  enabled: false,
  disabled: false,
  uninstalled: true,
};

const STORAGE_KEY = "modelswitcher.agents.sidebar.collapsed-groups";

export function parseAgentSidebarCollapsedGroups(raw: string | null): AgentSidebarCollapsedGroups {
  if (!raw) return { ...DEFAULT_AGENT_SIDEBAR_COLLAPSED_GROUPS };
  try {
    const value: unknown = JSON.parse(raw);
    if (
      typeof value === "object" &&
      value !== null &&
      "enabled" in value &&
      typeof value.enabled === "boolean" &&
      "disabled" in value &&
      typeof value.disabled === "boolean" &&
      "uninstalled" in value &&
      typeof value.uninstalled === "boolean"
    ) {
      return {
        enabled: value.enabled,
        disabled: value.disabled,
        uninstalled: value.uninstalled,
      };
    }
  } catch {
    // Ignore malformed or outdated local preferences.
  }
  return { ...DEFAULT_AGENT_SIDEBAR_COLLAPSED_GROUPS };
}

export function loadAgentSidebarCollapsedGroups(): AgentSidebarCollapsedGroups {
  try {
    return parseAgentSidebarCollapsedGroups(localStorage.getItem(STORAGE_KEY));
  } catch {
    return { ...DEFAULT_AGENT_SIDEBAR_COLLAPSED_GROUPS };
  }
}

export function saveAgentSidebarCollapsedGroups(groups: AgentSidebarCollapsedGroups): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(groups));
  } catch {
    // Storage can be unavailable in restricted WebView contexts.
  }
}
