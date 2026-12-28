import { useEffect, useMemo, useRef, useState } from "react";
import { useSnapshot } from "../../store";
import { api, type AgentInfo, type Subscription } from "../../api";
import { ThinkingLevelMapper } from "../ThinkingLevelMapper";
import {
  buildThinkingModels,
  normalizeMappings,
  serializeMappings,
  type MappingItem,
} from "../../utils/thinkingMapping";

/** 思考档位映射编辑区：保留即时编辑状态，并按顺序异步保存，避免刷新快照覆盖新操作。 */
export function AgentThinkingSection({ agent, subscriptions, onOpenPool }: {
  agent: AgentInfo;
  subscriptions: Subscription[];
  onOpenPool: () => void;
}) {
  const { run, reload } = useSnapshot();
  const source = useMemo(() => buildThinkingModels(agent, subscriptions), [agent.bindings, subscriptions]);
  const snapshotMappings = useMemo(
    () => normalizeMappings(agent.thinkingLevelMappings),
    [agent.thinkingLevelMappings],
  );
  const [mappings, setMappings] = useState<MappingItem[]>(snapshotMappings);
  const mappingsRef = useRef(mappings);
  const saveQueue = useRef<Promise<void>>(Promise.resolve());
  const pendingSaves = useRef(0);
  const snapshotKey = JSON.stringify(snapshotMappings);
  const lastSnapshotKey = useRef(snapshotKey);

  useEffect(() => {
    // 仅在后端快照确实变化且没有排队保存时同步编辑态，避免旧快照覆盖新操作。
    if (snapshotKey !== lastSnapshotKey.current) {
      lastSnapshotKey.current = snapshotKey;
      if (pendingSaves.current === 0) {
        mappingsRef.current = snapshotMappings;
        setMappings(snapshotMappings);
      }
    }
  }, [snapshotKey, snapshotMappings]);

  const commit = (next: MappingItem[]) => {
    mappingsRef.current = next;
    setMappings(next);
    const payload = serializeMappings(next);
    pendingSaves.current += 1;
    saveQueue.current = saveQueue.current.then(async () => {
      try {
        await run(() => api.setThinkingLevelMappings(agent.id, payload), {
          refresh: false,
        });
        await reload();
      } finally {
        pendingSaves.current -= 1;
      }
    });
  };

  return (
    <ThinkingLevelMapper
      models={source.models}
      hiddenNoThinkingCount={source.hiddenNoThinkingCount}
      tiers={agent.thinkingTiers ?? []}
      mappings={mappings}
      routeMode={agent.routeMode === "proxy" ? "proxy" : "direct"}
      autoMapping={agent.thinkingAutoMap}
      onAutoMappingChange={(enabled) => {
        void run(() => api.setThinkingAutoMap(agent.id, enabled));
      }}
      onChange={commit}
      onOpenPool={onOpenPool}
    />
  );
}
