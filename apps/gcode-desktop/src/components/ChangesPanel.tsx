import React, { useMemo, useState } from "react";
import {
  GitBranch,
  RefreshCw,
  X,
  FileCode2,
  MessageSquarePlus,
  Send,
  Trash2,
  ChevronDown,
  ChevronRight,
} from "lucide-react";
import type { GitChangesResp } from "../api";

interface ChangesPanelProps {
  changes: GitChangesResp | null;
  loading: boolean;
  onRefresh: () => void;
  onClose: () => void;
  onSendFeedback?: (prompt: string) => void;
  targetLabel?: string | null;
  onResetTarget?: () => void;
}

interface ParsedDiffLine {
  key: string;
  file: string;
  kind: "add" | "del" | "ctx" | "hunk" | "meta";
  oldLine: number | null;
  newLine: number | null;
  text: string;
}

interface ParsedDiffFile {
  file: string;
  lines: ParsedDiffLine[];
  additions: number;
  deletions: number;
}

interface DiffAnnotation {
  id: string;
  lineKey: string;
  file: string;
  lineNum: number | null;
  kind: "add" | "del" | "ctx";
  codeLine: string;
  note: string;
}

function parseUnifiedDiff(diff: string): ParsedDiffFile[] {
  const files: ParsedDiffFile[] = [];
  let current: ParsedDiffFile | null = null;
  let oldLine = 0;
  let newLine = 0;

  const rawLines = diff.split("\n");
  for (let i = 0; i < rawLines.length; i++) {
    const line = rawLines[i];
    if (line.startsWith("diff --git ")) {
      const match = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
      const file = match ? match[2] : line.replace(/^diff --git\s+/, "").trim();
      current = { file, lines: [], additions: 0, deletions: 0 };
      files.push(current);
      continue;
    }

    if (!current) {
      if (!line.trim()) continue;
      current = { file: "(未分类变更)", lines: [], additions: 0, deletions: 0 };
      files.push(current);
    }

    if (
      line.startsWith("index ") ||
      line.startsWith("--- ") ||
      line.startsWith("+++ ") ||
      line.startsWith("new file mode") ||
      line.startsWith("deleted file mode") ||
      line.startsWith("old mode") ||
      line.startsWith("new mode") ||
      line.startsWith("rename from") ||
      line.startsWith("rename to") ||
      line.startsWith("Binary files")
    ) {
      current.lines.push({
        key: `${current.file}::meta::${i}`,
        file: current.file,
        kind: "meta",
        oldLine: null,
        newLine: null,
        text: line,
      });
      continue;
    }

    if (line.startsWith("@@")) {
      const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
      if (m) {
        oldLine = Number.parseInt(m[1], 10);
        newLine = Number.parseInt(m[2], 10);
      }
      current.lines.push({
        key: `${current.file}::hunk::${i}`,
        file: current.file,
        kind: "hunk",
        oldLine: null,
        newLine: null,
        text: line,
      });
      continue;
    }

    if (line.startsWith("+")) {
      current.additions++;
      current.lines.push({
        key: `${current.file}::add::${newLine}::${i}`,
        file: current.file,
        kind: "add",
        oldLine: null,
        newLine,
        text: line,
      });
      newLine++;
    } else if (line.startsWith("-")) {
      current.deletions++;
      current.lines.push({
        key: `${current.file}::del::${oldLine}::${i}`,
        file: current.file,
        kind: "del",
        oldLine,
        newLine: null,
        text: line,
      });
      oldLine++;
    } else {
      current.lines.push({
        key: `${current.file}::ctx::${newLine}::${i}`,
        file: current.file,
        kind: "ctx",
        oldLine: oldLine > 0 ? oldLine : null,
        newLine: newLine > 0 ? newLine : null,
        text: line,
      });
      if (oldLine > 0) oldLine++;
      if (newLine > 0) newLine++;
    }
  }
  return files;
}

export const ChangesPanel: React.FC<ChangesPanelProps> = ({
  changes,
  loading,
  onRefresh,
  onClose,
  onSendFeedback,
  targetLabel,
  onResetTarget,
}) => {
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [collapsedFiles, setCollapsedFiles] = useState<Record<string, boolean>>({});
  const [annotations, setAnnotations] = useState<DiffAnnotation[]>([]);
  const [editingLine, setEditingLine] = useState<ParsedDiffLine | null>(null);
  const [draftNote, setDraftNote] = useState("");

  const parsedFiles = useMemo(
    () => (changes?.diff ? parseUnifiedDiff(changes.diff) : []),
    [changes?.diff]
  );

  const visibleFiles = useMemo(() => {
    if (!selectedFile) return parsedFiles;
    const matched = parsedFiles.filter((f) => f.file === selectedFile);
    return matched.length > 0 ? matched : parsedFiles;
  }, [parsedFiles, selectedFile]);

  const annotationsByLine = useMemo(() => {
    const map = new Map<string, DiffAnnotation[]>();
    for (const a of annotations) {
      const list = map.get(a.lineKey) || [];
      list.push(a);
      map.set(a.lineKey, list);
    }
    return map;
  }, [annotations]);

  const openEditorForLine = (line: ParsedDiffLine) => {
    if (line.kind !== "add" && line.kind !== "del" && line.kind !== "ctx") return;
    setEditingLine(line);
    setDraftNote("");
  };

  const commitAnnotation = () => {
    if (!editingLine) return;
    const note = draftNote.trim();
    if (!note) {
      setEditingLine(null);
      return;
    }
    const kind = editingLine.kind as "add" | "del" | "ctx";
    const lineNum = editingLine.newLine ?? editingLine.oldLine;
    setAnnotations((prev) => [
      ...prev,
      {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        lineKey: editingLine.key,
        file: editingLine.file,
        lineNum,
        kind,
        codeLine: editingLine.text,
        note,
      },
    ]);
    setEditingLine(null);
    setDraftNote("");
  };

  const removeAnnotation = (id: string) => {
    setAnnotations((prev) => prev.filter((a) => a.id !== id));
  };

  const handleSendAllFeedback = () => {
    if (!onSendFeedback || annotations.length === 0) return;
    const sections = annotations.map((a, idx) => {
      const loc = a.lineNum ? `${a.file}:${a.lineNum}` : a.file;
      const sideLabel = a.kind === "del" ? "（删除行）" : a.kind === "add" ? "（新增行）" : "";
      return [
        `${idx + 1}. \`${loc}\`${sideLabel}`,
        "```diff",
        a.codeLine,
        "```",
        `批注：${a.note}`,
      ].join("\n");
    });
    const prompt = [
      "请根据以下 Diff 行级批注逐条检查并修改代码：",
      "",
      ...sections,
    ].join("\n\n");
    onSendFeedback(prompt);
    setAnnotations([]);
    setEditingLine(null);
    setDraftNote("");
  };

  return (
    <aside className="flex h-full w-[460px] shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)]">
      {/* 面板头部 */}
      <div className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-3 select-none">
        <div className="flex items-center gap-2 text-sm font-medium text-[var(--text-primary)]">
          <GitBranch className="h-4 w-4 text-[var(--text-secondary)]" />
          <span>更改</span>
          {changes?.branch && (
            <span className="rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 font-mono text-xs text-[var(--text-muted)]">
              {changes.branch}
            </span>
          )}
          {annotations.length > 0 && (
            <span className="rounded-full bg-sky-500/20 px-1.5 py-0.5 font-mono text-[11px] font-medium text-sky-300">
              {annotations.length} 批注
            </span>
          )}
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={onRefresh}
            title="刷新更改"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            title="关闭拆分面板 (Ctrl+\)"
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* 内容区 */}
      {targetLabel && (
        <div className="flex items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-sky-500/10 px-3 py-1.5 text-xs text-sky-200">
          <span className="truncate">
            正在审查 <strong>{targetLabel}</strong>（行级批注将直接打回给该 Worker）
          </span>
          {onResetTarget && (
            <button
              type="button"
              onClick={onResetTarget}
              className="shrink-0 rounded border border-sky-400/30 px-1.5 py-0.5 text-[11px] hover:bg-sky-500/20"
            >
              切回主工作区
            </button>
          )}
        </div>
      )}
      <div className="flex-1 overflow-y-auto p-3 space-y-3">
        {!changes || !changes.is_git_repo ? (
          <div className="py-10 text-center text-xs text-[var(--text-muted)]">
            当前工作区不是 Git 仓库
          </div>
        ) : changes.files.length === 0 ? (
          <div className="py-10 text-center text-xs text-[var(--text-muted)]">
            工作区干净，暂无未提交更改
          </div>
        ) : (
          <>
            <div className="space-y-1">
              <div className="flex items-center justify-between px-1 text-xs font-medium text-[var(--text-muted)]">
                <span>变更文件 ({changes.files.length})</span>
                {selectedFile && (
                  <button
                    onClick={() => setSelectedFile(null)}
                    className="text-[11px] text-sky-400 hover:underline"
                  >
                    显示全部
                  </button>
                )}
              </div>
              <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-elevated)] divide-y divide-[var(--border-subtle)]">
                {changes.files.map((f) => {
                  const badgeColor =
                    f.status.includes("D")
                      ? "text-red-400"
                      : f.status.includes("A") || f.status.includes("?")
                        ? "text-emerald-400"
                        : "text-amber-300";
                  const isSelected = selectedFile === f.path;
                  return (
                    <button
                      key={`${f.status}-${f.path}`}
                      type="button"
                      onClick={() =>
                        setSelectedFile((prev) => (prev === f.path ? null : f.path))
                      }
                      className={`flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-xs transition ${
                        isSelected
                          ? "bg-[var(--bg-hover)]"
                          : "hover:bg-[var(--bg-hover)]/60"
                      }`}
                    >
                      <span className="flex items-center gap-1.5 min-w-0">
                        <FileCode2 className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                        <span className="truncate font-mono text-[var(--text-primary)]">
                          {f.path}
                        </span>
                      </span>
                      <span className={`shrink-0 font-mono font-semibold ${badgeColor}`}>
                        {f.status || "M"}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>

            {visibleFiles.length > 0 && (
              <div className="space-y-2">
                <div className="flex items-center justify-between px-1 text-xs text-[var(--text-muted)]">
                  <span className="font-medium">Diff 预览</span>
                  {onSendFeedback && (
                    <span className="text-[11px]">点击任意代码行添加批注</span>
                  )}
                </div>

                {visibleFiles.map((fileBlock) => {
                  const collapsed = Boolean(collapsedFiles[fileBlock.file]);
                  return (
                    <div
                      key={fileBlock.file}
                      className="overflow-hidden rounded-lg border border-[var(--border-subtle)] bg-[var(--code-bg)]"
                    >
                      <button
                        type="button"
                        onClick={() =>
                          setCollapsedFiles((prev) => ({
                            ...prev,
                            [fileBlock.file]: !prev[fileBlock.file],
                          }))
                        }
                        className="flex w-full items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-2.5 py-1.5 text-left text-xs"
                      >
                        <span className="flex items-center gap-1.5 min-w-0">
                          {collapsed ? (
                            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                          ) : (
                            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                          )}
                          <span className="truncate font-mono font-medium text-[var(--text-primary)]">
                            {fileBlock.file}
                          </span>
                        </span>
                        <span className="flex shrink-0 items-center gap-1.5 font-mono text-[11px]">
                          {fileBlock.additions > 0 && (
                            <span className="text-emerald-400">+{fileBlock.additions}</span>
                          )}
                          {fileBlock.deletions > 0 && (
                            <span className="text-red-400">-{fileBlock.deletions}</span>
                          )}
                        </span>
                      </button>

                      {!collapsed && (
                        <div className="overflow-x-auto py-1 font-mono text-xs leading-5 select-text">
                          {fileBlock.lines.map((line) => {
                            const annotatable =
                              Boolean(onSendFeedback) &&
                              (line.kind === "add" ||
                                line.kind === "del" ||
                                line.kind === "ctx");
                            const rowCls =
                              line.kind === "add"
                                ? "bg-emerald-500/12 text-emerald-300"
                                : line.kind === "del"
                                  ? "bg-red-500/12 text-red-300"
                                  : line.kind === "hunk"
                                    ? "bg-blue-500/8 text-blue-400"
                                    : line.kind === "meta"
                                      ? "text-[var(--text-muted)]"
                                      : "text-[var(--text-secondary)]";
                            const lineNotes = annotationsByLine.get(line.key) || [];
                            const isEditing = editingLine?.key === line.key;

                            return (
                              <React.Fragment key={line.key}>
                                <div
                                  onClick={() => annotatable && openEditorForLine(line)}
                                  className={`group flex items-start px-1.5 ${rowCls} ${
                                    annotatable
                                      ? "cursor-pointer hover:brightness-125"
                                      : ""
                                  }`}
                                >
                                  <span className="w-8 shrink-0 pr-1.5 text-right text-[10px] text-[var(--text-muted)] select-none">
                                    {line.newLine ?? line.oldLine ?? ""}
                                  </span>
                                  <span className="w-4 shrink-0 text-center select-none">
                                    {annotatable && (
                                      <MessageSquarePlus className="mt-1 inline h-3 w-3 text-sky-400 opacity-0 transition group-hover:opacity-100" />
                                    )}
                                  </span>
                                  <span className="min-w-0 flex-1 whitespace-pre">
                                    {line.text || " "}
                                  </span>
                                </div>

                                {/* 已保存的行内批注 */}
                                {lineNotes.map((a) => (
                                  <div
                                    key={a.id}
                                    className="mx-2 my-1 flex items-start justify-between gap-2 rounded-md border border-sky-500/35 bg-sky-500/10 px-2.5 py-1.5 font-sans text-xs text-[var(--text-primary)]"
                                  >
                                    <div className="min-w-0 flex-1 whitespace-pre-wrap break-words">
                                      <span className="mr-1.5 font-mono text-[10px] text-sky-300">
                                        {a.lineNum ? `L${a.lineNum}` : "批注"}
                                      </span>
                                      {a.note}
                                    </div>
                                    <button
                                      type="button"
                                      onClick={(e) => {
                                        e.stopPropagation();
                                        removeAnnotation(a.id);
                                      }}
                                      title="删除批注"
                                      className="shrink-0 rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-red-400"
                                    >
                                      <Trash2 className="h-3 w-3" />
                                    </button>
                                  </div>
                                ))}

                                {/* 内联批注输入框 */}
                                {isEditing && (
                                  <div
                                    onClick={(e) => e.stopPropagation()}
                                    className="mx-2 my-1.5 rounded-lg border border-sky-500/50 bg-[var(--bg-elevated)] p-2 font-sans shadow-md"
                                  >
                                    <div className="mb-1 flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                                      <span>
                                        批注 {line.file}
                                        {line.newLine ?? line.oldLine
                                          ? `:${line.newLine ?? line.oldLine}`
                                          : ""}
                                      </span>
                                      <span>Enter 保存 · Esc 取消</span>
                                    </div>
                                    <textarea
                                      rows={2}
                                      autoFocus
                                      value={draftNote}
                                      onChange={(e) => setDraftNote(e.target.value)}
                                      onKeyDown={(e) => {
                                        if (e.key === "Escape") {
                                          e.preventDefault();
                                          setEditingLine(null);
                                        } else if (
                                          e.key === "Enter" &&
                                          !e.shiftKey
                                        ) {
                                          e.preventDefault();
                                          commitAnnotation();
                                        }
                                      }}
                                      placeholder="写下你的修改意见或疑问..."
                                      className="w-full resize-none rounded border border-[var(--border-subtle)] bg-[var(--bg-primary)] px-2 py-1.5 text-xs text-[var(--text-primary)] outline-none focus:border-sky-400"
                                    />
                                    <div className="mt-1.5 flex justify-end gap-1.5">
                                      <button
                                        type="button"
                                        onClick={() => setEditingLine(null)}
                                        className="rounded px-2 py-0.5 text-xs text-[var(--text-muted)] hover:bg-[var(--bg-hover)]"
                                      >
                                        取消
                                      </button>
                                      <button
                                        type="button"
                                        onClick={commitAnnotation}
                                        disabled={!draftNote.trim()}
                                        className="rounded bg-sky-500 px-2.5 py-0.5 text-xs font-medium text-white transition hover:bg-sky-400 disabled:opacity-40"
                                      >
                                        添加批注
                                      </button>
                                    </div>
                                  </div>
                                )}
                              </React.Fragment>
                            );
                          })}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </>
        )}
      </div>

      {/* 底部批注汇总发送条 */}
      {onSendFeedback && annotations.length > 0 && (
        <div className="flex shrink-0 items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-2 select-none">
          <span className="text-xs text-[var(--text-secondary)]">
            已批注 <strong className="text-sky-300">{annotations.length}</strong> 处
          </span>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() => {
                setAnnotations([]);
                setEditingLine(null);
              }}
              className="rounded-md px-2 py-1 text-xs text-[var(--text-muted)] transition hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              清空
            </button>
            <button
              type="button"
              onClick={handleSendAllFeedback}
              className="flex items-center gap-1.5 rounded-md bg-sky-500 px-3 py-1 text-xs font-medium text-white transition hover:bg-sky-400"
            >
              <Send className="h-3.5 w-3.5" />
              <span>发送给当前会话</span>
            </button>
          </div>
        </div>
      )}
    </aside>
  );
};
