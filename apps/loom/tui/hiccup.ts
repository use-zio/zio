/**
 * hiccup.ts — loom's hiccup data → OpenTUI elements.
 *
 * One contract, three renderers: the web console (apps/loom/web),
 * this TUI, and Emacs all consume the same vectors produced by
 * libs/loom/ui.zio. Same whitelist as the zio side and the web side:
 * layout vocabulary only, strings render as text, never as markup.
 *
 * Reference implementation — NOT yet run; the exact @opentui/react
 * element names follow the sst/opentui docs at integration time.
 */
import type { ReactElement } from "react";
import { Box, Text } from "@opentui/react";

export type Hiccup =
  | string
  | number
  | null
  | [tag: string, ...rest: unknown[]]
  | Hiccup[];

/** The attrs slot, if present, is exactly one map element. */
function attrsOf(node: unknown[]): Record<string, unknown> | null {
  const second = node[1];
  return second !== null && typeof second === "object" && !Array.isArray(second)
    ? (second as Record<string, unknown>)
    : null;
}

function childrenStart(node: unknown[]): number {
  return attrsOf(node) !== null ? 2 : 1;
}

const isNode = (x: unknown): x is [string, ...unknown[]] =>
  Array.isArray(x) && typeof x[0] === "string";

function boxProps(attrs: Record<string, unknown> | null) {
  // `class` is the one attribute the contract allows; the TUI maps the
  // panel/kv/metric classes the reference components emit to borders.
  const cls = String(attrs?.["class"] ?? "");
  return cls.includes("loom-ui-")
    ? { border: true, borderStyle: "rounded" as const }
    : {};
}

export function renderHiccup(node: Hiccup, width = 64): ReactElement {
  if (node === null || node === undefined) return <text> </text>;
  if (typeof node === "string" || typeof node === "number") {
    return <text>{String(node)}</text>;
  }
  if (!Array.isArray(node)) return <text> </text>;

  // Not a node — a collection of children.
  if (!isNode(node)) {
    return <>{node.map((child) => renderHiccup(child, width))}</>;
  }

  const [tag] = node;
  const attrs = attrsOf(node);
  const kids = node.slice(childrenStart(node)).map((c) => renderHiccup(c, width));

  switch (tag) {
    case "div":
      return <box flexDirection="column" {...boxProps(attrs)}>{kids}</box>;
    case "h1":
    case "h2":
    case "h3":
      return <text fg="#7ee2d0">{kids}</text>;
    case "p":
      return <text>{kids}</text>;
    case "strong":
      return <text attributes="bold">{kids}</text>;
    case "em":
      return <text attributes="italic">{kids}</text>;
    case "pre":
    case "code":
      return <text fg="#c4b5fd">{kids}</text>;
    case "ul":
    case "ol":
    case "table":
      return <box flexDirection="column">{kids}</box>;
    case "li":
      return <text>{"• "}{kids}</text>;
    case "tr":
      return <box flexDirection="row">{kids}</box>;
    case "td":
    case "th":
      return <box width={Math.floor(width / 2)}>{kids}</box>;
    case "br":
      return <text> </text>;
    case "hr":
      return <text fg="#3a3a48">{"─".repeat(width)}</text>;
    case "blockquote":
      return <text fg="#8f8fa3">{"│ "}{kids}</text>;
    default:
      // The zio side already refused unknown tags; reaching here means
      // the two whitelists drifted. Say so instead of guessing.
      return <text fg="#f87171">{`[ui: unknown tag "${tag}"]`}</text>;
  }
}
