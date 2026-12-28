import { useEffect, useMemo, useRef, useState } from "react";
import { useSnapshot, useToast } from "../../store";
import { api, type AgentInfo, type Subscription } from "../../api";
import { ThinkingLevelMapper } from "../ThinkingLevelMapper";
import {
  buildThinkingModels,
  normalizeMappings,
  serializeMappings,
  type BindingKey,
  type MappingItem,
} from "../../utils/thinkingMapping";

type SaveState = "idle" | "saving" | "saved" | "error";

/** 思考档位映射编辑区：保留即时编辑状态，并按顺序异步保存，避免刷新快照覆盖新操作。 */
export function AgentThinkingSection({ agent, subscriptions, onOpenPool }: {
  agent: AgentInfo;
  subscriptions: Subscription[];
  onOpenPool: () => void;
}) {
  const { run, reload } = useSnapshot();
  const toast = useToast();
  const source = useMemo(() => buildThinkingModels(agent, subscriptions), [agent.bindings, subscriptions]);
  const snapshotMappings = useMemo(
    () => normalizeMappings(agent.thinkingLevelMappings),
    [agent.thinkingLevelMappings],
  );
  const [mappings, setMappings] = useState<MappingItem[]>(snapshotMappings);
  const mappingsRef = useRef(mappings);
  const saveQueue = useRef<Promise<void>>(Promise.resolve());
  const pendingSaves = useRef(0);
  const saveErrorRef = useRef(false);
  const [saveState, setSaveState] = useState<SaveState>("idle");
  const [saveErrors, setSaveErrors] = useState<string[]>([]);
  const [unmatched, setUnmatched] = useState<Record<BindingKey, string[]>>({});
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

  const commit = (next: MappingItem[], keepUnmatched = false) => {
    const previous = mappingsRef.current;
    mappingsRef.current = next;
    setMappings(next);
    setSaveState("saving");
    setSaveErrors([]);
    if (!keepUnmatched) setUnmatched({});
    const payload = serializeMappings(next);
    pendingSaves.current += 1;
    saveQueue.current = saveQueue.current.then(async () => {
      try {
        const result = await api.setThinkingLevelMappings(agent.id, payload);
        if (result.applied) {
          saveErrorRef.current = false;
          if (result.message) toast(result.message);
        } else {
          saveErrorRef.current = true;
          setSaveErrors(result.errors.length > 0 ? result.errors : [result.message]);
          if (result.message) toast(result.message);
        }
        await reload();
      } catch (error) {
        saveErrorRef.current = true;
        setSaveErrors([String(error)]);
        if (mappingsRef.current === next) {
          mappingsRef.current = previous;
          setMappings(previous);
        }
      } finally {
        pendingSaves.current -= 1;
        if (pendingSaves.current === 0) {
          setSaveState(saveErrorRef.current ? "error" : "saved");
          saveErrorRef.current = false;
        }
      }
    });
  };

  const recommend = () => {
    const revision = mappingsRef.current;
    setSaveState("saving");
    setSaveErrors([]);
    void (async () => {
      try {
        const result = await api.recommendThinkingMappings(agent.id);
        if (mappingsRef.current !== revision) return;
        setUnmatched(result.unmatched);
        commit(normalizeMappings(result.mappings), true);
      } catch (error) {
        saveErrorRef.current = true;
        setSaveState("error");
        setSaveErrors([String(error)]);
      }
    })();
  };

  return (
    <ThinkingLevelMapper
      models={source.models}
      hiddenNoThinkingCount={source.hiddenNoThinkingCount}
      tiers={agent.thinkingTiers ?? []}
      mappings={mappings}
      routeMode={agent.routeMode === "proxy" ? "proxy" : "direct"}
      projection={agent.thinkingProjection}
      autoMapping={agent.thinkingAutoMap}
      saveState={saveState}
      saveErrors={saveErrors}
      unmatched={unmatched}
      onRecommend={recommend}
      onAutoMappingChange={(enabled) => {
        void run(async () => {
          const result = await api.setThinkingAutoMap(agent.id, enabled);
          if (!result.applied) {
            saveErrorRef.current = true;
            setSaveState("error");
            setSaveErrors(result.errors.length > 0 ? result.errors : [result.message]);
          }
          return result.applied ? result.message : "";
        });
      }}
      onChange={commit}
      onOpenPool={onOpenPool}
    />
  );
}
