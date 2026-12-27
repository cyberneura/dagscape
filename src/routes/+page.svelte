<script lang="ts">
  import { onMount, tick } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { open as openDialog } from "@tauri-apps/plugin-dialog";
  import { load as loadStore, type Store } from "@tauri-apps/plugin-store";
  import { clampSize, dragResize, keyResize, type ResizeBounds } from "$lib/resize";
  import { api, type RefLabel, type RepoSummary } from "$lib/api";
  import { RowCache } from "$lib/rowCache";
  import type { BaseMark, Compare } from "$lib/compare";
  import { GitHub } from "$lib/github";
  import CommitList from "$lib/CommitList.svelte";
  import CommitDetail from "$lib/CommitDetail.svelte";
  import RefSidebar from "$lib/RefSidebar.svelte";

  const MAX_RECENT = 10;
  // Menu event of an Open Recent item, followed by the path (recent.rs)
  const RECENT_PREFIX = "open-recent:";

  let store: Store | null = null;
  let summary = $state<RepoSummary | null>(null);
  let cache = $state.raw<RowCache>(new RowCache(0));
  let selected = $state<number | null>(null);
  let selectedOid = $state<string | null>(null);
  let selectedRefs = $state<RefLabel[]>([]);
  // The commit marked to compare others with, and whether the detail shows the comparison from it to
  // the selected commit. Selecting another commit ends the comparison but keeps the mark
  let compareBase = $state<BaseMark | null>(null);
  let comparing = $state(false);
  // Counts the times a comparison was called off, so that one still waiting for its rows does not
  // come back (e.g. Swap during a reload, then Esc)
  let compareSeq = 0;
  let includeRemotes = $state(true);
  let recent = $state<string[]>([]);
  let error = $state<string | null>(null);
  let loading = $state(false);
  let query = $state("");
  let hits = $state<number[]>([]);
  let hitPos = $state(0);
  // Commit id of the hit at hitPos, to find it again after a reload has moved the rows. null while
  // it is not known (its row is still being fetched).
  let hitOid: string | null = null;
  // Pane sizes, in px. Restored from the store once it is loaded; saved when a drag ends.
  let detailHeight = $state(320);
  let sidebarWidth = $state(224);
  let fileListWidth = $state(320);
  // null = the commit header fits its content (the default until the separator is dragged).
  let headerHeight = $state<number | null>(null);
  let showSidebar = $state(true);
  let list = $state<CommitList | undefined>();
  let commitDetail = $state<CommitDetail | undefined>();
  let searchInput = $state<HTMLInputElement | undefined>();
  // Generation number to drop the older result when open / reload overlap
  let generation = 0;
  // Counts what applySummary has shown, to stop the rest of an open once it is replaced or closed
  let showSeq = 0;
  // Numbers to drop stale results that come back late after quick successive selections / searches
  let selectSeq = 0;
  let searchSeq = 0;
  // While open is loading, ignore reloads from the old repository's watcher / the Reload button.
  // Otherwise the reload finishes first and the summary is the old repository while the Rust
  // session is the new one
  let opening = false;
  // The reload in progress. Rust swaps the rows before the webview does, so an index asked for in
  // between would be read against the wrong rows; whatever looks one up waits for this first (it
  // would wait for the session lock in Rust anyway)
  let reloading: Promise<void> | null = null;
  let reloadQueued = false;
  let closing: Promise<void> | null = null;

  const compare: Compare = {
    get base() {
      return compareBase;
    },
    setBase(base) {
      compareBase = base;
      endCompare();
    },
    compareWith(oid) {
      if (compareBase) void selectOid(oid, false, compareBase);
    },
  };
  // Derived, so that a new mark object for the same commit does not fetch the detail again
  const detailBase = $derived(comparing ? (compareBase?.oid ?? null) : null);
  const detailBaseRefs = $derived(summary?.refs.filter((r) => r.oid === detailBase) ?? []);
  const hitSet = $derived(new Set(hits));
  const github = $derived(new GitHub(summary?.remotes ?? []));
  const status = $derived(
    loading
      ? "Loading…"
      : summary
        ? `${summary.total.toLocaleString()} commits · ${summary.load_ms} ms`
        : "",
  );

  /** Shows a newly opened repository, or the start screen; nothing of the previous one stays. */
  function applySummary(s: RepoSummary | null): number {
    summary = s;
    cache = new RowCache(s?.total ?? 0);
    selected = null;
    selectedOid = null;
    selectedRefs = [];
    compareBase = null;
    endCompare();
    clearSearch();
    return ++showSeq;
  }

  // One write at a time, so that the last change is also the last one saved
  let recentSaved: Promise<unknown> = Promise.resolve();
  function saveRecent(paths: string[]): Promise<unknown> {
    recent = paths;
    recentSaved = recentSaved.then(() => store?.set("recent", paths)).catch((e) => (error = String(e)));
    return recentSaved;
  }

  async function rememberRecent(path: string) {
    await saveRecent([path, ...recent.filter((p) => p !== path)].slice(0, MAX_RECENT));
  }

  async function forgetRecent(path: string) {
    if (!recent.includes(path)) return;
    await saveRecent(recent.filter((p) => p !== path));
  }

  async function showOpened(s: RepoSummary) {
    const shown = applySummary(s);
    await rememberRecent(s.path);
    if (shown !== showSeq) return;
    await getCurrentWindow().setTitle(`${s.name} — Dagscape`);
    if (shown !== showSeq) return;
    await selectOid(s.head?.oid ?? null, true);
  }

  async function clearRecent() {
    await saveRecent([]);
  }

  // The File menu follows the list and the open repository. One update at a time: two sent together
  // may arrive in either order
  let menuUpdate: Promise<void> = Promise.resolve();
  // Derived, so that a reload (a new summary) does not rebuild the menu
  const repoOpen = $derived(summary !== null);
  $effect(() => {
    const paths = $state.snapshot(recent);
    const open = repoOpen;
    menuUpdate = menuUpdate
      .then(() => api.updateFileMenu(paths, open))
      .catch((e) => console.error("Failed to update the File menu", e));
  });

  /** Back to the start screen. Also calls off an open or a reload in progress. */
  async function closeRepo() {
    if (!summary) return;
    generation++;
    opening = false;
    loading = false;
    error = null;
    applySummary(null);
    closing = api.closeRepo();
    try {
      await closing;
      if (!summary) await getCurrentWindow().setTitle("Dagscape");
    } catch (e) {
      error = String(e);
    }
  }

  /**
   * After an open that failed or whose result was dropped, Rust may have another repository open
   * than the one shown (two opens overlapped), or changes were ignored meanwhile. Bring them back
   * together: the reload shows what is open, and the start screen has nothing open.
   */
  function syncSession() {
    if (opening) return;
    if (summary) void reload();
    else closing = api.closeRepo();
  }

  async function openRepo(path: string) {
    const gen = ++generation;
    loading = true;
    opening = true;
    error = null;
    try {
      // Sent together, the close could take effect after the open
      await closing?.catch(() => {});
      if (gen !== generation) return;
      const s = await api.openRepo(path, includeRemotes);
      if (gen !== generation) {
        syncSession();
        return;
      }
      await showOpened(s);
    } catch (e) {
      if (gen !== generation) return;
      error = String(e);
      opening = false;
      syncSession();
      await forgetRecent(path);
    } finally {
      if (gen === generation) {
        loading = false;
        opening = false;
      }
    }
  }

  /** Reloads run one at a time, so the rows on the Rust side and here are swapped in step. A
   * request during a reload runs once more after it, however many come. */
  function reload(): Promise<void> {
    if (reloading && reloadQueued) return reloading;
    reloadQueued = reloading !== null;
    const run = (reloading ?? Promise.resolve())
      .then(() => {
        if (reloading === run) reloadQueued = false;
        return runReload();
      })
      .finally(() => {
        if (reloading === run) reloading = null;
      });
    reloading = run;
    return run;
  }

  async function reloadSettled() {
    while (reloading) await reloading;
  }

  /** Swaps in the new graph but keeps what is being read: the commit (so its detail, file and
   * scroll position are left alone), the search hit and the list's scroll position. */
  async function runReload() {
    if (!summary || opening) return;
    const gen = ++generation;
    const oldCache = cache;
    const resume = oldCache.pause();
    let swapped = false;
    loading = true;
    try {
      // A fetch already sent could otherwise be answered after the swap
      await oldCache.settled();
      if (gen !== generation) return;
      const s = await api.reloadRepo(includeRemotes);
      swapped = true;
      if (gen !== generation) return;
      if (s.path !== summary.path) {
        // Two opens overlapped and the later one failed: Rust kept the earlier one, dropped here
        void showOpened(s);
        return;
      }
      const nextCache = new RowCache(s.total);
      let found: number[] = [];
      let foundFor = "";
      // Look everything up before touching the state, so nothing is shown half-updated. The rows on
      // screen stay clickable meanwhile, so look again if the user moved on.
      for (;;) {
        if (gen !== generation) return;
        const oid = selectedOid;
        const hit = hitOid;
        const base = compareBase;
        const q = query.trim();
        if (q !== foundFor) {
          found = q ? await api.searchCommits(q) : [];
          foundFor = q;
        }
        const index = oid ? await api.rowIndexOf(oid) : null;
        const baseIndex = base ? await api.rowIndexOf(base.oid) : null;
        const hitIndex = hit ? await api.rowIndexOf(hit) : null;
        const pos = Math.max(0, hitIndex === null ? -1 : found.indexOf(hitIndex));
        if (index !== null) await nextCache.ensure(index, index + 1);
        if (found.length > 0) await nextCache.ensure(found[pos], found[pos] + 1);
        if (gen !== generation) return;
        if (oid !== selectedOid || base !== compareBase || hit !== hitOid || q !== query.trim()) continue;

        const row = index === null ? null : nextCache.get(index);
        const keepScroll = list?.getScrollTop() ?? 0;
        const moved = index !== selected;
        const wasVisible = selected !== null && (list?.isVisible(selected) ?? false);
        summary = s;
        cache = nextCache;
        selected = index;
        // null when the commit is gone (a rebase, or Remotes switched off): the detail closes
        selectedOid = row?.oid ?? null;
        selectedRefs = row?.refs ?? [];
        if (baseIndex === null) compareBase = null;
        if (baseIndex === null) endCompare();
        // Not endCompare(): a comparison with another commit may be waiting for this reload
        else if (!row) comparing = false;
        hits = found;
        hitPos = pos;
        hitOid = found.length > 0 ? (nextCache.get(found[pos])?.oid ?? null) : null;
        await tick();
        list?.setScrollTop(keepScroll);
        // New commits push the rows down. Follow the selection only if it was on screen, so that
        // scrolling away from it is not undone
        if (index !== null && moved && wasVisible) list?.ensureVisible(index);
        commitDetail?.refresh();
        return;
      }
    } catch (e) {
      if (gen === generation) error = String(e);
    } finally {
      // Even when the result was dropped, the old cache must not mix in rows of the new graph
      if (swapped) oldCache.retire();
      resume();
      if (gen === generation) loading = false;
    }
  }

  async function chooseRepo() {
    const dir = await openDialog({ directory: true, multiple: false, title: "Open Git Repository" });
    if (typeof dir === "string") await openRepo(dir);
  }

  async function toggleRemotes() {
    includeRemotes = !includeRemotes;
    await store?.set("includeRemotes", includeRemotes);
    await reload();
  }

  /** With `from`, shows what changed from that commit rather than the commit itself. */
  async function selectIndex(index: number | null, from: BaseMark | null = null) {
    const seq = ++selectSeq;
    const compareNow = compareSeq;
    selected = index;
    if (index === null) {
      selectedOid = null;
      selectedRefs = [];
      comparing = false;
      return;
    }
    list?.ensureVisible(index);
    const c = cache;
    if (!c.get(index)) {
      await c.ensure(index, index + 1);
      if (c !== cache || seq !== selectSeq) return;
    }
    const row = c.get(index);
    selectedOid = row?.oid ?? null;
    selectedRefs = row?.refs ?? [];
    // Called off (Esc) while waiting for the row: the commit is shown on its own
    if (compareNow !== compareSeq) from = null;
    comparing = row !== undefined && from !== null;
    if (from) compareBase = from;
  }

  function endCompare() {
    comparing = false;
    compareSeq++;
  }

  function swapCompare() {
    if (!compareBase || !selectedOid) return;
    const label = selectedRefs[0]?.name ?? selectedOid.slice(0, 7);
    void selectOid(compareBase.oid, false, { oid: selectedOid, label });
  }

  function compareParent(parent: string) {
    compareSeq++;
    compareBase = { oid: parent, label: parent.slice(0, 7) };
    comparing = true;
  }

  async function selectOid(oid: string | null, center: boolean, from: BaseMark | null = null) {
    if (!oid) return;
    const compareNow = compareSeq;
    const seq = ++selectSeq;
    await reloadSettled();
    const gen = generation;
    const [index, fromIndex] = await Promise.all([
      api.rowIndexOf(oid),
      from && api.rowIndexOf(from.oid),
    ]);
    if (seq !== selectSeq || (from && compareNow !== compareSeq)) return;
    // A reload started while asking, so the answer may be from either graph: ask again
    if (gen !== generation) return selectOid(oid, center, from);
    if (index === null) return;
    if (from) {
      // Gone with the reload just waited for
      if (fromIndex === null) return;
      // Fetch the row first: called off while waiting, the comparison must not move the selection
      const c = cache;
      await c.ensure(index, index + 1);
      if (seq !== selectSeq || compareNow !== compareSeq) return;
      if (c !== cache) return selectOid(oid, center, from);
    }
    if (center) list?.scrollToCenter(index);
    await selectIndex(index, from);
  }

  let searchTimer: ReturnType<typeof setTimeout> | undefined;
  function clearSearch() {
    clearTimeout(searchTimer);
    searchSeq++;
    query = "";
    hits = [];
    hitPos = 0;
    hitOid = null;
  }

  function onQueryInput() {
    clearTimeout(searchTimer);
    hitOid = null;
    searchTimer = setTimeout(runSearch, 200);
  }

  async function runSearch() {
    if (!summary) return;
    const seq = ++searchSeq;
    const q = query.trim();
    if (!q) {
      hits = [];
      hitPos = 0;
      return;
    }
    await reloadSettled();
    if (seq !== searchSeq) return;
    const gen = generation;
    const found = await api.searchCommits(q);
    if (seq !== searchSeq) return;
    if (gen !== generation) {
      // A reload started while asking: search the new rows. Opening another repository drops it
      if (reloading) await runSearch();
      return;
    }
    hits = found;
    if (found.length > 0) goToHit(0);
    else hitPos = 0;
  }

  function stepHit(delta: number) {
    if (hits.length === 0) return;
    goToHit((hitPos + delta + hits.length) % hits.length);
  }

  async function goToHit(pos: number) {
    hitPos = pos;
    const index = hits[pos];
    list?.scrollToCenter(index);
    void selectIndex(index);
    // Not from the selection: another commit may be picked before this row is here
    const c = cache;
    await c.ensure(index, index + 1);
    if (c === cache && hits[hitPos] === index) hitOid = c.get(index)?.oid ?? null;
  }

  function focusSearch() {
    searchInput?.focus();
    searchInput?.select();
  }

  function onMenu(id: string) {
    if (id === "open-repo") chooseRepo();
    else if (id === "reload-repo") reload();
    else if (id === "find") focusSearch();
    else if (id === "close-repo") closeRepo();
    else if (id === "clear-recent") clearRecent();
    else if (id.startsWith(RECENT_PREFIX)) openRepo(id.slice(RECENT_PREFIX.length));
  }

  function onKeydown(e: KeyboardEvent) {
    const target = e.target;
    // Not the Remotes checkbox
    const inInput = target === searchInput;
    if (inInput) {
      if (e.key === "Escape") {
        (target as HTMLElement).blur();
        clearSearch();
        // A comparison still waiting for its rows; one that is shown takes an Esc of its own
        compareSeq++;
      } else if (e.key === "Enter") {
        e.preventDefault();
        stepHit(e.shiftKey ? -1 : 1);
      }
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key === "f") {
      e.preventDefault();
      focusSearch();
      return;
    }
    if (e.key === "Escape") {
      if (comparing) e.preventDefault();
      // Also one still waiting for its rows
      endCompare();
      return;
    }
    // A focused audio / video preview (or the PDF frame's owner) uses the arrows and Home / End
    // itself (volume, seeking); selecting another commit would unmount it mid-playback.
    if (target instanceof HTMLMediaElement || target instanceof HTMLIFrameElement) return;
    if (!summary || summary.total === 0) return;
    const total = summary.total;
    const current = selected ?? -1;
    let next: number;
    switch (e.key) {
      case "ArrowDown":
      case "j":
        next = Math.min(total - 1, current + 1);
        break;
      case "ArrowUp":
      case "k":
        next = Math.max(0, current - 1);
        break;
      case "PageDown":
        next = Math.min(total - 1, current + (list?.pageSize() ?? 20));
        break;
      case "PageUp":
        next = Math.max(0, current - (list?.pageSize() ?? 20));
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = total - 1;
        break;
      default:
        return;
    }
    e.preventDefault();
    selectIndex(next);
  }

  // The same bounds for the drag, the keys, a restored value and a window that shrank, so a
  // size saved on a big screen cannot push the other panes off a small one. The window size is
  // state so the separators' aria-valuemax follows it.
  let windowWidth = $state(0);
  let windowHeight = $state(0);
  const detailBounds: ResizeBounds = { min: 120, max: () => windowHeight - 200 };
  const sidebarBounds: ResizeBounds = { min: 120, max: () => windowWidth - 400 };

  function startDetailResize(e: PointerEvent) {
    dragResize(e, {
      ...detailBounds,
      axis: "y",
      start: detailHeight,
      invert: true,
      onchange: (h) => (detailHeight = h),
      ondone: (h) => void store?.set("detailHeight", h),
    });
  }

  function startSidebarResize(e: PointerEvent) {
    dragResize(e, {
      ...sidebarBounds,
      axis: "x",
      start: sidebarWidth,
      onchange: (w) => (sidebarWidth = w),
      ondone: (w) => void store?.set("sidebarWidth", w),
    });
  }

  function onDetailKey(e: KeyboardEvent) {
    const h = keyResize(e, {
      ...detailBounds,
      axis: "y",
      current: detailHeight,
      invert: true,
      onchange: (v) => (detailHeight = v),
    });
    if (h === null) return;
    e.preventDefault();
    e.stopPropagation();
    void store?.set("detailHeight", h);
  }

  function onSidebarKey(e: KeyboardEvent) {
    const w = keyResize(e, {
      ...sidebarBounds,
      axis: "x",
      current: sidebarWidth,
      onchange: (v) => (sidebarWidth = v),
    });
    if (w === null) return;
    e.preventDefault();
    e.stopPropagation();
    void store?.set("sidebarWidth", w);
  }

  function saveFileListWidth(w: number) {
    void store?.set("fileListWidth", w);
  }

  function saveHeaderHeight(h: number | null) {
    void store?.set("headerHeight", h);
  }

  function clampPanes() {
    windowWidth = window.innerWidth;
    windowHeight = window.innerHeight;
    detailHeight = clampSize(detailHeight, detailBounds);
    sidebarWidth = clampSize(sidebarWidth, sidebarBounds);
  }

  onMount(() => {
    const unlisteners: Array<() => void> = [];
    let disposed = false;
    clampPanes();
    (async () => {
      store = await loadStore("settings.json");
      includeRemotes = (await store.get<boolean>("includeRemotes")) ?? true;
      detailHeight = (await store.get<number>("detailHeight")) ?? detailHeight;
      sidebarWidth = (await store.get<number>("sidebarWidth")) ?? sidebarWidth;
      fileListWidth = (await store.get<number>("fileListWidth")) ?? fileListWidth;
      headerHeight = (await store.get<number | null>("headerHeight")) ?? headerHeight;
      clampPanes();
      unlisteners.push(await listen("repo-changed", () => reload()));
      unlisteners.push(await listen<string>("menu", (e) => onMenu(e.payload)));
      unlisteners.push(
        await getCurrentWebview().onDragDropEvent((e) => {
          if (e.payload.type === "drop" && e.payload.paths[0]) openRepo(e.payload.paths[0]);
        }),
      );
      // After the listeners: it fills File > Open Recent, whose items need them
      recent = ((await store.get<string[]>("recent")) ?? []).slice(0, MAX_RECENT);
      if (disposed) return;
      const initial = await api.initialPath();
      if (initial) await openRepo(initial);
      else if (recent[0]) await openRepo(recent[0]);
    })();
    return () => {
      disposed = true;
      unlisteners.forEach((u) => u());
    };
  });
</script>

<svelte:window onkeydown={onKeydown} onresize={clampPanes} />

<div class="flex h-screen flex-col">
  <div
    class="flex h-10 shrink-0 items-center gap-2 border-b border-neutral-300 bg-neutral-100 px-2 text-[12px] dark:border-neutral-700 dark:bg-neutral-800"
  >
    <button class="btn" onclick={() => (showSidebar = !showSidebar)} title="Toggle sidebar">☰</button>
    <button class="btn" onclick={chooseRepo} title="Open Repository (⌘O)">Open…</button>
    <button class="btn" onclick={reload} disabled={!summary} title="Reload (⌘R)">Reload</button>
    <label class="flex items-center gap-1">
      <input type="checkbox" checked={includeRemotes} onchange={toggleRemotes} />
      Remotes
    </label>
    <div class="min-w-0 flex-1 truncate text-neutral-600 dark:text-neutral-300" title={summary?.path}>
      {summary?.path ?? ""}
    </div>
    <div class="text-neutral-500 tabular-nums">{status}</div>
    <input
      bind:this={searchInput}
      bind:value={query}
      oninput={onQueryInput}
      placeholder="Search (⌘F)"
      class="selectable w-56 rounded border border-neutral-300 bg-white px-2 py-0.5 dark:border-neutral-600 dark:bg-neutral-900"
    />
    {#if query.trim()}
      <span class="w-14 text-right text-neutral-500 tabular-nums">
        {hits.length ? `${hitPos + 1}/${hits.length}` : "0"}
      </span>
      <button class="btn" onclick={() => stepHit(-1)} title="Previous (Shift+Enter)">↑</button>
      <button class="btn" onclick={() => stepHit(1)} title="Next (Enter)">↓</button>
    {/if}
  </div>

  {#if error}
    <div class="flex shrink-0 items-center gap-2 bg-red-600 px-3 py-1 text-xs text-white">
      <span class="flex-1 truncate">{error}</span>
      <button onclick={() => (error = null)}>✕</button>
    </div>
  {/if}

  <div class="flex min-h-0 flex-1">
    {#if showSidebar}
      <div
        class="shrink-0 overflow-hidden bg-neutral-50 dark:bg-neutral-800/60"
        style="width:{sidebarWidth}px"
      >
        <RefSidebar
          refs={summary?.refs ?? []}
          activeOid={selectedOid}
          {github}
          {compare}
          onjump={(oid) => selectOid(oid, true)}
        />
      </div>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
      <!-- A focusable separator is the WAI-ARIA window-splitter pattern; Svelte's a11y rules only know the static kind. -->
      <div
        class="w-1.5 shrink-0 cursor-col-resize touch-none bg-neutral-300 hover:bg-blue-400 focus:bg-blue-400 focus:outline-none dark:bg-neutral-700"
        onpointerdown={startSidebarResize}
        onkeydown={onSidebarKey}
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize sidebar"
        aria-valuenow={sidebarWidth}
        aria-valuemin={sidebarBounds.min}
        aria-valuemax={sidebarBounds.max()}
        tabindex="0"
      ></div>
    {/if}
    <div class="flex min-w-0 flex-1 flex-col">
      {#if !summary}
        <div class="flex flex-1 flex-col items-center justify-center gap-3 text-neutral-500">
          <div class="text-lg">Open a Git repository</div>
          <button class="btn" onclick={chooseRepo}>Open Repository… (⌘O)</button>
          <div class="text-xs">or drop a folder onto this window</div>
          {#if recent.length > 0}
            <div class="mt-4 w-[28rem] text-xs">
              <div class="mb-1 font-semibold uppercase">Recent</div>
              {#each recent as path (path)}
                <button
                  class="block w-full truncate rounded px-2 py-1 text-left hover:bg-neutral-500/10"
                  onclick={() => openRepo(path)}
                  title={path}>{path}</button
                >
              {/each}
            </div>
          {/if}
        </div>
      {:else}
        <div class="min-h-0 flex-1">
          <CommitList
            bind:this={list}
            {cache}
            maxLanes={summary.max_lanes}
            {selected}
            hits={hitSet}
            headOid={summary.head?.oid ?? null}
            {github}
            {compare}
            onselect={(index) => selectIndex(index)}
          />
        </div>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
        <!-- A focusable separator is the WAI-ARIA window-splitter pattern; Svelte's a11y rules only know the static kind. -->
        <div
          class="h-1.5 shrink-0 cursor-row-resize touch-none bg-neutral-300 hover:bg-blue-400 focus:bg-blue-400 focus:outline-none dark:bg-neutral-700"
          onpointerdown={startDetailResize}
          onkeydown={onDetailKey}
          role="separator"
          aria-orientation="horizontal"
          aria-label="Resize commit detail"
          aria-valuenow={detailHeight}
          aria-valuemin={detailBounds.min}
          aria-valuemax={detailBounds.max()}
          tabindex="0"
        ></div>
        <div class="shrink-0 bg-white dark:bg-neutral-900" style="height:{detailHeight}px">
          <CommitDetail
            bind:this={commitDetail}
            oid={selectedOid}
            refs={selectedRefs}
            {github}
            {compare}
            base={detailBase}
            baseRefs={detailBaseRefs}
            onswap={swapCompare}
            onendcompare={endCompare}
            oncompareparent={compareParent}
            bind:fileListWidth
            onfilelistresized={saveFileListWidth}
            bind:headerHeight
            onheaderresized={saveHeaderHeight}
            onjump={(oid) => selectOid(oid, true)}
          />
        </div>
      {/if}
    </div>
  </div>
</div>
