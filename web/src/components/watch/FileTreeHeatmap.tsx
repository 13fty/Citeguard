import React, { useMemo, useState } from "react";
import type { FileHeatEntry, WatchEventKind } from "../../types";

interface FileTreeHeatmapProps {
  files: FileHeatEntry[];
  activeFilePath: string | null;
  livePulsePath: string | null;
  truncatedIndex: boolean;
  onSelectFile: (relPath: string) => void;
}

interface TreeNode {
  name: string;
  relPath: string;
  isDir: boolean;
  entry?: FileHeatEntry;
  children: TreeNode[];
  dirTouches: number;
  dirHasAlert: boolean;
}

function buildFileTree(files: FileHeatEntry[]): TreeNode[] {
  const rootChildren = new Map<string, TreeNode>();

  function getOrCreateDir(
    map: Map<string, TreeNode>,
    name: string,
    relPath: string,
  ): TreeNode {
    let existing = map.get(name);
    if (!existing) {
      existing = {
        name,
        relPath,
        isDir: true,
        children: [],
        dirTouches: 0,
        dirHasAlert: false,
      };
      map.set(name, existing);
    }
    return existing;
  }

  // Build hierarchical map
  const dirMaps = new Map<TreeNode, Map<string, TreeNode>>();

  for (const file of files) {
    const parts = file.rel_path.split("/").filter(Boolean);
    if (parts.length === 0) continue;

    let currentMap = rootChildren;
    let prefix = "";

    for (let i = 0; i < parts.length - 1; i++) {
      const seg = parts[i];
      prefix = prefix ? `${prefix}/${seg}` : seg;
      const dirNode = getOrCreateDir(currentMap, seg, prefix);
      dirNode.dirTouches += file.touch_count;
      if (file.is_sensitive && (file.modified_from_baseline || file.deleted)) {
        dirNode.dirHasAlert = true;
      }
      let childMap = dirMaps.get(dirNode);
      if (!childMap) {
        childMap = new Map<string, TreeNode>();
        dirMaps.set(dirNode, childMap);
      }
      currentMap = childMap;
    }

    const fileName = parts[parts.length - 1];
    currentMap.set(`file:${fileName}`, {
      name: fileName,
      relPath: file.rel_path,
      isDir: false,
      entry: file,
      children: [],
      dirTouches: file.touch_count,
      dirHasAlert: file.is_sensitive && (file.modified_from_baseline || file.deleted),
    });
  }

  function finalize(map: Map<string, TreeNode>): TreeNode[] {
    const arr = Array.from(map.values());
    for (const node of arr) {
      if (node.isDir) {
        const sub = dirMaps.get(node);
        node.children = sub ? finalize(sub) : [];
      }
    }
    arr.sort((a, b) => {
      if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
      return a.name.localeCompare(b.name);
    });
    return arr;
  }

  return finalize(rootChildren);
}

function kindShortBadge(kind: WatchEventKind | null): { text: string; cls: string } | null {
  switch (kind) {
    case "create":
      return { text: "NEW", cls: "chip-create" };
    case "modify":
      return { text: "MOD", cls: "chip-modify" };
    case "delete":
      return { text: "DEL", cls: "chip-delete" };
    case "read":
      return { text: "READ", cls: "chip-read" };
    case "search":
      return { text: "FIND", cls: "chip-read" };
    case "revert":
      return { text: "REV", cls: "chip-revert" };
    default:
      return null;
  }
}

export function FileTreeHeatmap({
  files,
  activeFilePath,
  livePulsePath,
  truncatedIndex,
  onSelectFile,
}: FileTreeHeatmapProps): React.JSX.Element {
  const [search, setSearch] = useState<string>("");
  const [onlyTouched, setOnlyTouched] = useState<boolean>(false);
  const [collapsedDirs, setCollapsedDirs] = useState<Record<string, boolean>>({});

  const filteredFiles = useMemo(() => {
    const q = search.trim().toLowerCase();
    return files.filter((f) => {
      if (onlyTouched && f.touch_count === 0 && !f.modified_from_baseline && !f.deleted) {
        return false;
      }
      if (q && !f.rel_path.toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }, [files, onlyTouched, search]);

  const tree = useMemo(() => buildFileTree(filteredFiles), [filteredFiles]);

  const activeAncestors = useMemo(() => {
    const set = new Set<string>();
    if (!activeFilePath) return set;
    const parts = activeFilePath.split("/");
    let acc = "";
    for (let i = 0; i < parts.length - 1; i++) {
      acc = acc ? `${acc}/${parts[i]}` : parts[i];
      set.add(acc);
    }
    return set;
  }, [activeFilePath]);

  const touchedCount = useMemo(
    () => files.filter((f) => f.touch_count > 0 || f.modified_from_baseline || f.deleted).length,
    [files],
  );

  function toggleDir(relPath: string): void {
    setCollapsedDirs((prev) => ({ ...prev, [relPath]: !prev[relPath] }));
  }

  function renderNode(node: TreeNode, depth: number): React.JSX.Element {
    if (node.isDir) {
      const autoExpand =
        search.trim().length > 0 || onlyTouched || activeAncestors.has(node.relPath);
      const isCollapsed = autoExpand ? false : Boolean(collapsedDirs[node.relPath]);
      return (
        <div key={`dir:${node.relPath}`}>
          <div
            className={`tree-row tree-dir ${node.dirTouches > 0 ? "warm" : ""}`}
            style={{ paddingLeft: 8 + depth * 14 }}
            onClick={() => toggleDir(node.relPath)}
          >
            <span className="tree-chevron">{isCollapsed ? "▸" : "▾"}</span>
            <span className="tree-name">{node.name}</span>
            {node.dirHasAlert && <span className="tree-alert-dot" title="包含敏感变更">!</span>}
            {node.dirTouches > 0 && <span className="tree-heat-count">{node.dirTouches}</span>}
          </div>
          {!isCollapsed && node.children.map((child) => renderNode(child, depth + 1))}
        </div>
      );
    }

    const entry = node.entry!;
    const isActive = activeFilePath === entry.rel_path;
    const isPulsing = livePulsePath === entry.rel_path;
    const badge = kindShortBadge(entry.last_event_kind);
    const heatOpacity = Math.min(0.32, entry.touch_count * 0.06);

    return (
      <div
        key={`file:${entry.rel_path}`}
        className={`tree-row tree-file ${isActive ? "active" : ""} ${isPulsing ? "pulsing" : ""} ${entry.deleted ? "deleted" : ""}`}
        style={{
          paddingLeft: 18 + depth * 14,
          boxShadow:
            entry.touch_count > 0 && !isActive
              ? `inset 3px 0 0 rgba(59, 130, 246, ${0.35 + heatOpacity})`
              : undefined,
        }}
        onClick={() => onSelectFile(entry.rel_path)}
        title={entry.rel_path}
      >
        <span className="tree-file-lead">
          {isPulsing ? (
            <span className="pulse-dot emerald" />
          ) : entry.is_sensitive ? (
            <span className="tree-sensitive-ico" title="敏感文件">
              🔒
            </span>
          ) : (
            <span className="tree-file-dot" />
          )}
        </span>
        <span className="tree-name">{node.name}</span>
        <span className="tree-meta">
          {entry.lines_added > 0 && <span className="delta-add">+{entry.lines_added}</span>}
          {entry.lines_removed > 0 && <span className="delta-del">-{entry.lines_removed}</span>}
          {badge && <span className={`mini-chip ${badge.cls}`}>{badge.text}</span>}
        </span>
      </div>
    );
  }

  return (
    <aside className="watch-pane watch-tree-pane">
      <div className="pane-header">
        <div>
          <strong>文件树热力图</strong>
          <span className="pane-sub">
            {files.length} 文件 · {touchedCount} 活跃
          </span>
        </div>
        <button
          className={`btn-micro ${onlyTouched ? "active" : ""}`}
          onClick={() => setOnlyTouched((v) => !v)}
          title="仅显示本次会话中发生过改动或读取的文件"
        >
          {onlyTouched ? "仅活跃 ✓" : "仅活跃"}
        </button>
      </div>

      <div className="tree-search-wrap">
        <input
          className="tree-search-input"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          placeholder="过滤文件路径..."
        />
      </div>

      {truncatedIndex && (
        <div className="tree-notice">
          目录文件数超过 10,000 上限，已截断初始索引（新改动文件仍会实时捕获）。
        </div>
      )}

      <div className="tree-scroll">
        {tree.length === 0 ? (
          <div className="pane-empty">
            {onlyTouched ? "暂无活跃变更文件，等待 Agent 操作..." : "未找到匹配的文件"}
          </div>
        ) : (
          tree.map((node) => renderNode(node, 0))
        )}
      </div>
    </aside>
  );
}
