import { Menu } from "@tauri-apps/api/menu";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { RefKind, RemoteInfo, Tracking } from "./api";

export interface LinkTarget {
  name: string;
  kind: RefKind;
  tracking: Tracking | null;
}

export class GitHub {
  private readonly webByRemote: Map<string, string>;
  private readonly defaultWeb: string | null;

  constructor(remotes: RemoteInfo[]) {
    this.webByRemote = new Map(
      remotes.filter((r) => r.web_url).map((r) => [r.name, r.web_url as string]),
    );
    this.defaultWeb = this.webByRemote.get("origin") ?? this.webByRemote.values().next().value ?? null;
  }

  get available(): boolean {
    return this.defaultWeb !== null;
  }

  refUrl(ref: LinkTarget, oid: string): string | null {
    if (ref.tracking) {
      const web = this.webByRemote.get(ref.tracking.remote);
      return web ? `${web}/tree/${encodePath(ref.tracking.branch)}` : null;
    }
    if (!this.defaultWeb) return null;
    switch (ref.kind) {
      case "tag":
        return `${this.defaultWeb}/releases/tag/${encodePath(ref.name)}`;
      case "head":
        return this.commitUrl(oid);
      case "branch":
      case "remote":
        return null;
    }
  }

  commitUrl(oid: string): string | null {
    return this.defaultWeb && `${this.defaultWeb}/commit/${oid}`;
  }

  /** GitHub's two-dot comparison: the direct diff of the two commits, as shown here. */
  compareUrl(base: string, oid: string): string | null {
    return this.defaultWeb && `${this.defaultWeb}/compare/${base}..${oid}`;
  }

  fileUrl(oid: string, path: string, line?: number | null): string | null {
    if (!this.defaultWeb) return null;
    return `${this.defaultWeb}/blob/${oid}/${encodePath(path)}${line ? `#L${line}` : ""}`;
  }

  // GitHub gives each file on the commit page an anchor diff-<SHA-256 of the path>
  async diffUrl(oid: string, path: string, line?: { side: "L" | "R"; no: number }): Promise<string | null> {
    const base = this.commitUrl(oid);
    if (!base) return null;
    const hash = await sha256Hex(path);
    if (!hash) return base;
    return `${base}#diff-${hash}${line ? `${line.side}${line.no}` : ""}`;
  }
}

function encodePath(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}

async function sha256Hex(text: string): Promise<string | null> {
  // crypto.subtle is available only in a secure context
  if (!globalThis.crypto?.subtle) return null;
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

export interface LinkItem {
  text: string;
  url: string | null | Promise<string | null>;
}

export interface ActionItem {
  text: string;
  action: () => void;
}

// popup() resolves as soon as the menu is shown, so close() before a choice would lose the action.
// Close the previous menu when the next one opens, so at most one stays on the Rust side
let lastMenu: Menu | null = null;

// With nothing to offer (no action, and no URL because the remote is not on GitHub), leave it to
// the webview's default menu.
// Replacing the default menu loses Copy, so add it when text is selected
export async function showContextMenu(e: MouseEvent, links: LinkItem[], actions: ActionItem[] = []): Promise<void> {
  const openable = links.filter((i) => i.url !== null);
  if (openable.length === 0 && actions.length === 0) return;
  e.preventDefault();
  e.stopPropagation();
  const hasSelection = (window.getSelection()?.toString() ?? "") !== "";
  const groups = [
    hasSelection ? [{ item: "Copy" as const }] : [],
    actions,
    openable.map((link) => ({
      text: link.text,
      action: async () => {
        const url = await link.url;
        if (url) await openUrl(url);
      },
    })),
  ].filter((group) => group.length > 0);
  const menu = await Menu.new({
    items: groups.flatMap((group, i) => (i > 0 ? [{ item: "Separator" as const }, ...group] : group)),
  });
  const previous = lastMenu;
  lastMenu = menu;
  await previous?.close();
  await menu.popup();
}
