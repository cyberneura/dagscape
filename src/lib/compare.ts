import type { ActionItem } from "./github";

/** The commit chosen as the base of a comparison, and how to call it in menus. */
export interface BaseMark {
  oid: string;
  label: string;
}

export interface Compare {
  base: BaseMark | null;
  setBase: (base: BaseMark | null) => void;
  /** Shows what changed from the base to this commit. */
  compareWith: (oid: string) => void;
}

/** Context menu items for a commit, or for a ref that points at it (`label` is then its name). */
export function compareItems(compare: Compare, oid: string, label: string): ActionItem[] {
  const { base } = compare;
  if (base?.oid === oid) return [{ text: "Clear Compare Base", action: () => compare.setBase(null) }];
  const items = [{ text: "Set as Compare Base", action: () => compare.setBase({ oid, label }) }];
  if (base) items.push({ text: `Compare with ${base.label}`, action: () => compare.compareWith(oid) });
  return items;
}
