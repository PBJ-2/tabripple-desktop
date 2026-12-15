// TabRipple Session Bridge. TabRipple Desktop attaches to this service worker over its own DevTools pipe and calls
// `self.trBridge.*` with Runtime.evaluate. Nothing here listens to the network, the pages or other extensions.
//
// A DevTools target id (what TabRipple tracks) maps to a Chrome tab id through chrome.debugger.getTargets(); chrome.tabs and
// chrome.tabGroups then read and change pins and groups, which have no DevTools command of their own.
// chrome.sessions and chrome.history feed the menu bar's History menu (read when the menu opens; nothing is stored here).
//
// Chrome keeps running the copy of this script it stored when it first registered the worker, even after the file changes, so
// TabRipple evaluates this whole file in the worker every time it attaches (core/src/bridge.rs `attach_bridge`). Keep it a plain
// assignment that can run again: no listeners or other side effects at the top level.
self.trBridge = {
  marker: 1,

  // Pins, groups, window and sound state (`audible`, see below) of every normal tab, keyed by DevTools target id; groups with title, colour and collapsed state.
  async state() {
    const [tabs, targets] = await Promise.all([chrome.tabs.query({}), chrome.debugger.getTargets()]);
    const byTab = new Map(targets.filter((t) => t.type === 'page' && t.tabId !== undefined).map((t) => [t.tabId, t.id]));
    // Groups are read by the ids the tabs carry: chrome.tabGroups.query({}) fails with "No current window" while no window is focused.
    const groups = [];
    for (const id of new Set(tabs.map((t) => t.groupId).filter((g) => g >= 0))) {
      try {
        groups.push(await chrome.tabGroups.get(id));
      } catch (e) {
        // the group closed while reading
      }
    }
    return JSON.stringify({
      tabs: tabs.filter((t) => byTab.has(t.id)).map((t) => ({ target: byTab.get(t.id), window: t.windowId, index: t.index, pinned: t.pinned, group: t.groupId, audible: !!t.audible })),
      groups: groups.map((g) => ({ id: g.id, window: g.windowId, title: g.title || '', color: g.color, collapsed: g.collapsed })),
    });
  },

  // Chrome's own sound state of the tabs, keyed by DevTools target id: `known` are the tabs chrome.tabs reports, `audible` those that made sound in the
  // last couple of seconds (any frame, Web Audio included; a tab the user muted still counts). TabRipple reads it before it puts a tab to sleep and
  // keeps a short history of it: a player going through a silent stretch is not audible, so "not audible now" alone does not mean nothing plays.
  async audible() {
    const [tabs, targets] = await Promise.all([chrome.tabs.query({}), chrome.debugger.getTargets()]);
    const byTab = new Map(targets.filter((t) => t.type === 'page' && t.tabId !== undefined).map((t) => [t.tabId, t.id]));
    const mine = tabs.filter((t) => byTab.has(t.id));
    return JSON.stringify({ known: mine.map((t) => byTab.get(t.id)), audible: mine.filter((t) => t.audible).map((t) => byTab.get(t.id)) });
  },

  // plan = { moves: [{ window, anchors: [target…], targets: [target…] }…], pins: [target…], groups: [{ title, color, collapsed, targets: [target…] }…] }.
  // Returns what could not be applied. Moves come first: a group can only take tabs of one window.
  async apply(planJson) {
    const plan = JSON.parse(planJson);
    const targets = await chrome.debugger.getTargets();
    const tabOf = new Map(targets.filter((t) => t.type === 'page' && t.tabId !== undefined).map((t) => [t.id, t.tabId]));
    const failed = [];
    for (const m of plan.moves || []) {
      try {
        await this.moveHome(m, tabOf);
      } catch (e) {
        failed.push(['move', m.window, String(e)]);
      }
    }
    for (const target of plan.pins || []) {
      const id = tabOf.get(target);
      try {
        if (id === undefined) throw new Error('no tab');
        await chrome.tabs.update(id, { pinned: true });
      } catch (e) {
        failed.push(['pin', target, String(e)]);
      }
    }
    for (const g of plan.groups || []) {
      const ids = (g.targets || []).map((t) => tabOf.get(t)).filter((id) => id !== undefined);
      if (!ids.length) {
        failed.push(['group', g.title, 'no tabs']);
        continue;
      }
      try {
        // Tabs of one group are in one window; a pinned tab cannot join a group.
        const groupId = await chrome.tabs.group({ tabIds: ids });
        await chrome.tabGroups.update(groupId, { title: g.title || '', color: g.color || 'grey', collapsed: !!g.collapsed });
      } catch (e) {
        failed.push(['group', g.title, String(e)]);
      }
    }
    return JSON.stringify(failed);
  },

  // Moves the tabs of one restored window to the end of the window TabRipple recorded as its home (m.window), in m.targets order.
  // Only into that window: never into the window an anchor tab is in now (the user may have dragged it away), and only when every
  // anchor tab still open is in that window, which also checks that the DevTools window id names the same window here.
  // Tabs are moved one by one, so a tab closed meanwhile is skipped instead of failing the rest. Throws when nothing was moved for a reason.
  async moveHome(m, tabOf) {
    await chrome.windows.get(m.window); // throws when the window is gone
    const live = async (target) => {
      const id = tabOf.get(target);
      if (id === undefined) return undefined;
      try {
        return await chrome.tabs.get(id);
      } catch (e) {
        return undefined; // closed since
      }
    };
    const anchors = (await Promise.all((m.anchors || []).map(live))).filter((t) => t);
    if (!anchors.length) throw new Error('no tab is known to be in the window any more');
    const away = anchors.find((t) => t.windowId !== m.window);
    if (away) throw new Error(`tab ${away.id} is now in window ${away.windowId}, not ${m.window}; left as it is`);
    let moved = 0;
    for (const target of m.targets || []) {
      const tab = await live(target);
      if (!tab) continue;
      try {
        await chrome.tabs.move(tab.id, { windowId: m.window, index: -1 });
        moved += 1;
      } catch (e) {
        // closed between the check and the move
      }
    }
    if (!moved) throw new Error('no tabs');
  },

  // The menu bar's History menu, like Chrome's: recently closed tabs and windows (chrome.sessions) and recently visited pages
  // (chrome.history), newest first. TabRipple's own pages (frozen copies, archive, settings) are left out of the visited list.
  async historyMenu(maxClosed, maxVisited) {
    const own = (url) => /^(tabripple|chrome-extension|devtools|chrome-untrusted):/i.test(url || '');
    const tab = (t) => ({ id: t.sessionId || '', title: t.title || '', url: t.url || '' });
    const [closed, visits] = await Promise.all([
      chrome.sessions.getRecentlyClosed({ maxResults: maxClosed }),
      chrome.history.search({ text: '', startTime: 0, maxResults: maxVisited * 3 }),
    ]);
    return JSON.stringify({
      closed: closed
        .map((s) =>
          s.tab
            ? { kind: 'tab', ...tab(s.tab) }
            : s.window
              ? { kind: 'window', id: s.window.sessionId || '', tabs: (s.window.tabs || []).map(tab) }
              : null,
        )
        .filter((e) => e && e.id),
      visited: visits
        .filter((v) => v.url && !own(v.url))
        .slice(0, maxVisited)
        .map((v) => ({ title: v.title || '', url: v.url })),
    });
  },

  // Restores one recently closed tab or window (or one tab of a closed window) the way Chrome's History menu does.
  async restoreClosed(sessionId) {
    await chrome.sessions.restore(sessionId);
    return 'ok';
  },

  // ---- Bookmarks (device sync). Ids are the profile's own integers; the roots are told apart by `folderType`
  // (bookmarks-bar, other, mobile, managed), never by title or id.

  // Counts bookmark changes since the listeners were put in (once per worker: the listeners outlive a re-run of this script, so a second
  // run finds `trBookmarkWatch` and adds nothing). TabRipple reads the number now and then and syncs when it moved.
  bookmarkWatch() {
    if (!self.trBookmarkWatch) {
      // `epoch` names this worker's counting: a counter that starts over (the worker restarted) comes with another epoch.
      const watch = { n: 0, epoch: `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}` };
      for (const name of ['onCreated', 'onChanged', 'onMoved', 'onRemoved', 'onChildrenReordered', 'onImportEnded']) {
        chrome.bookmarks[name].addListener(() => {
          watch.n += 1;
        });
      }
      self.trBookmarkWatch = watch;
    }
    return self.trBookmarkWatch;
  },

  // The number of bookmark changes seen so far (puts the listeners in on the first call).
  bookmarkSeq() {
    return String(this.bookmarkWatch().n);
  },

  // Every bookmark and folder as `[id, parentId, index, title, url or null, folderType or null, dateAdded]`, parents before children, in tree order.
  // The change count is read before the tree, so a change that happens while reading is counted again next time. `epoch` tells whether the count
  // is still the one of the earlier reads (the same worker) or started over.
  async bookmarkTree() {
    const watch = this.bookmarkWatch();
    const seq = watch.n;
    const tree = await chrome.bookmarks.getTree();
    const nodes = [];
    const stack = [...tree[0].children].reverse();
    while (stack.length) {
      const node = stack.pop();
      nodes.push([node.id, node.parentId || '0', node.index === undefined ? 0 : node.index, node.title || '', node.url === undefined ? null : node.url, node.folderType || null, node.dateAdded || 0]);
      if (node.children) for (let i = node.children.length - 1; i >= 0; i -= 1) stack.push(node.children[i]);
    }
    return JSON.stringify({ seq, epoch: watch.epoch, nodes });
  },

  // Applies a list of edits in order and answers one `{ ok, id?, node?, error? }` per edit (a failed edit does not stop the rest). `node` is the
  // node read back after the write (`{ parent, index, title, url }`), so the caller records what Chrome holds and not what it asked for.
  //  { op: 'create', ref, parent, title, url? }   a bookmark (url) or folder at the end of `parent`; `ref` names it for later edits
  //  { op: 'update', id, title?, url?, expect: { title, url } }   only when the node still has `expect` (the value the caller read)
  //  { op: 'moveEnd', id, parent, expect? }       to the end of `parent`; `expect` may name `parent` and `index` (where the caller read the node)
  //  { op: 'remove', id, expect }                 one node (a folder only when it is empty: Chrome refuses otherwise, so a bookmark the user
  //                                               put in meanwhile is never lost); only when it still has `expect` (title, url, parent, index)
  // `parent` and `id` are Chrome ids, or `{ ref }` for a node made earlier in this list.
  async bookmarkApply(editsJson) {
    const edits = JSON.parse(editsJson);
    const made = {};
    const idOf = (x) => (x && typeof x === 'object' ? made[x.ref] : x);
    // Whether the node is still as the caller read it: every named part must match (`title`/`url` together, `parent`, `index`).
    const same = async (id, expect) => {
      if (!expect) return true;
      const [node] = await chrome.bookmarks.get(id);
      if (expect.title !== undefined && node.title !== expect.title) return false;
      if (expect.url !== undefined && (node.url === undefined ? null : node.url) !== expect.url) return false;
      if (expect.parent !== undefined && node.parentId !== expect.parent) return false;
      if (expect.index !== undefined && node.index !== expect.index) return false;
      return true;
    };
    // The node as Chrome holds it after a write. A failed read does not undo the write: the edit is then answered without `node`.
    const back = async (id) => {
      try {
        const [node] = await chrome.bookmarks.get(id);
        return { parent: node.parentId, index: node.index, title: node.title, url: node.url === undefined ? null : node.url };
      } catch (e) {
        return undefined;
      }
    };
    const out = [];
    for (const e of edits) {
      try {
        if (e.op === 'create') {
          const parentId = idOf(e.parent);
          if (parentId === undefined) throw new Error('parent was not made');
          const args = { parentId, title: e.title };
          if (e.url !== undefined && e.url !== null) args.url = e.url;
          const node = await chrome.bookmarks.create(args);
          if (e.ref) made[e.ref] = node.id;
          out.push({ ok: true, id: node.id, node: await back(node.id) });
        } else if (e.op === 'update') {
          const id = idOf(e.id);
          if (!(await same(id, e.expect))) throw new Error('changed');
          const changes = {};
          if (e.title !== undefined) changes.title = e.title;
          if (e.url !== undefined) changes.url = e.url;
          await chrome.bookmarks.update(id, changes);
          out.push({ ok: true, id, node: await back(id) });
        } else if (e.op === 'moveEnd') {
          const id = idOf(e.id);
          const parentId = idOf(e.parent);
          if (parentId === undefined || id === undefined) throw new Error('not made');
          if (!(await same(id, e.expect))) throw new Error('changed');
          await chrome.bookmarks.move(id, { parentId });
          out.push({ ok: true, id, node: await back(id) });
        } else if (e.op === 'remove') {
          const id = idOf(e.id);
          if (!(await same(id, e.expect))) throw new Error('changed');
          await chrome.bookmarks.remove(id);
          out.push({ ok: true, id, removed: true });
        } else {
          throw new Error('unknown edit');
        }
      } catch (err) {
        out.push({ ok: false, error: String(err && err.message ? err.message : err).slice(0, 120) });
      }
    }
    return JSON.stringify(out);
  },
};
