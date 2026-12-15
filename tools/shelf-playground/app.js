// Slipstream Shelf 1:1 Interactive Visual Replica & Live Design Lab
// All geometry, colors, and behaviors map directly to crates/cloudwind-shelf-ui/ui/*.slint

(function () {
  const I = window.ShelfIcons;
  const D = window.ShelfData;
  const STORAGE_KEY = 'slipstream-shelf-lab-v2';

  // ── Application State ──────────────────────────────────────────────────────
  const state = {
    tokens: loadSavedTokens(),
    items: JSON.parse(JSON.stringify(D.INITIAL_ITEMS)),
    categories: JSON.parse(JSON.stringify(D.INITIAL_CATEGORIES)),
    devices: JSON.parse(JSON.stringify(D.INITIAL_DEVICES)),

    shelfOpen: true,
    showAbout: false,
    activeTabId: 'history',     // 'history' | 'favorites' | 'quick-send' | category id
    filterMode: false,
    activeTypeFilter: 'all',    // all | text | image | video | link | color | file | secret
    searchQuery: '',

    addingCategory: false,
    newCategoryName: '',

    selectedIds: [],            // ordered array of selected item ids
    focusedIndex: -1,
    keyboardNav: false,
    ctrlHeld: false,
    copiedCardId: '',
    copiedTimer: null,

    stackIds: [],               // ordered array of queued item ids in paste stack
    stackArmed: false,

    preview: {
      open: false,
      itemId: null,
      editing: false,
      editIsNew: false,
      editTitle: '',
      editBody: '',
      zoom: 1,
      panX: 0,
      panY: 0,
      videoPlaying: false,
      videoStarted: false,
      videoState: 'idle', // idle | playing | paused | loading | unsupported
      videoProgress: 0.28,
      videoMuted: false,
      videoTimer: null,
      secretRevealed: false,
      secretCountdown: 60,
      secretTimer: null,
    },

    toast: null,
    toastTimer: null,

    sendStatus: {
      active: false,
      stateLabel: 'Sending to Pixel 8…',
      verb: 'Sending…',
      targetAlias: 'Pixel 8',
      progress: 0.62,
      isError: false,
      isDone: false,
      finished: false,
      queued: false,
    },

    statusNotch: {
      visible: false,
      kind: 'received', // received | sent | queued | error
    },

    ctxMenu: null, // { type: 'card' | 'pill', id, x, y, page, colorExpanded }

    labOpen: false,
    labTab: 'layout',
    labCornerLeft: false,
    draggedPillId: null,
    draggedCardId: null,
  };

  function loadSavedTokens() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        return Object.assign({}, D.SLINT_DEFAULTS, JSON.parse(raw));
      }
    } catch (_) {}
    return Object.assign({}, D.SLINT_DEFAULTS);
  }

  function saveTokens() {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(state.tokens));
    } catch (_) {}
  }

  // ── DOM References ─────────────────────────────────────────────────────────
  const els = {
    wallpaperLayer: document.getElementById('wallpaperLayer'),
    workArea: document.getElementById('workArea'),
    shelfAnchor: document.getElementById('shelfAnchor'),
    notchShell: document.getElementById('notchShell'),
    notchBody: document.getElementById('notchBody'),
    flareStart: document.getElementById('flareStart'),
    flareEnd: document.getElementById('flareEnd'),
    previewPanel: document.getElementById('previewPanel'),
    statusNotchHost: document.getElementById('statusNotchHost'),
    ctxBackdrop: document.getElementById('ctxBackdrop'),
    ctxMenu: document.getElementById('ctxMenu'),
    labFab: document.getElementById('labFab'),
    labFabIcon: document.getElementById('labFabIcon'),
    labDiffBadge: document.getElementById('labDiffBadge'),
    toggleShelfFab: document.getElementById('toggleShelfFab'),
    taskbarShelfBtn: document.getElementById('taskbarShelfBtn'),
    taskbarClock: document.getElementById('taskbarClock'),
    labDrawer: document.getElementById('labDrawer'),
    labTabs: document.getElementById('labTabs'),
    labBody: document.getElementById('labBody'),
    labCloseBtn: document.getElementById('labCloseBtn'),
    labSwapCornerBtn: document.getElementById('labSwapCornerBtn'),
    labResetBtn: document.getElementById('labResetBtn'),
    labExportBtn: document.getElementById('labExportBtn'),
    exportBackdrop: document.getElementById('exportBackdrop'),
    exportCode: document.getElementById('exportCode'),
    exportCopyBtn: document.getElementById('exportCopyBtn'),
    exportCloseBtn: document.getElementById('exportCloseBtn'),
  };

  // ── Helpers ────────────────────────────────────────────────────────────────
  function esc(str) {
    return String(str == null ? '' : str)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function hexToRgbStr(hex) {
    const rgb = D.parseHex(hex);
    return rgb ? `${rgb[0]}, ${rgb[1]}, ${rgb[2]}` : '0, 0, 0';
  }

  function isVertical() {
    return state.tokens.edge === 'left' || state.tokens.edge === 'right';
  }

  function isLight() {
    return state.tokens.theme === 'light';
  }

  function clamp(v, lo, hi) {
    return Math.max(lo, Math.min(hi, v));
  }

  function showToast(text, kind, action, onAction) {
    clearTimeout(state.toastTimer);
    state.toast = { text, kind: kind || 'info', action: action || '', onAction };
    renderToastInShelf();
    state.toastTimer = setTimeout(() => {
      state.toast = null;
      renderToastInShelf();
    }, 3200);
  }

  function getFilteredItems() {
    let list = state.items;
    if (state.tokens.mode === 'stack') {
      const map = new Map(state.items.map((it) => [it.id, it]));
      return state.stackIds.map((id) => map.get(id)).filter(Boolean);
    }

    if (state.activeTabId === 'favorites') {
      list = list.filter((it) => it.favorite && !it.isQuickSend);
    } else if (state.activeTabId === 'quick-send') {
      list = list.filter((it) => it.isQuickSend);
    } else if (state.activeTabId === 'history') {
      list = list.filter((it) => !it.isQuickSend);
    } else {
      list = list.filter((it) => !it.isQuickSend && it.categoryId === state.activeTabId);
    }

    if (state.filterMode && state.activeTypeFilter !== 'all') {
      list = list.filter((it) => {
        if (state.activeTypeFilter === 'secret') return !!it.secretConcealed;
        if (state.activeTypeFilter === 'text') return it.kind === 'text' && !it.secretConcealed;
        return it.kind === state.activeTypeFilter;
      });
    }

    const q = state.searchQuery.trim().toLowerCase();
    if (q) {
      if (q.startsWith('type:')) {
        const want = q.slice(5).trim();
        list = list.filter((it) => {
          if (want === 'secret' || want === 'secrets') return !!it.secretConcealed;
          return it.kind.startsWith(want);
        });
      } else {
        list = list.filter((it) => {
          const hay = [
            it.title, it.customTitle, it.subtitle, it.bodyText,
            it.sourceName, it.fileExt, it.secretLabel, it.linkUrl,
          ].filter(Boolean).join(' ').toLowerCase();
          return hay.includes(q);
        });
      }
    }
    return list;
  }

  function findSearchJumpCategory() {
    const q = state.searchQuery.trim().toLowerCase();
    if (!q) return null;
    return state.categories.find((c) => c.name.toLowerCase().startsWith(q)) || null;
  }

  function countForTab(tabId) {
    if (tabId === 'history') return state.items.filter((i) => !i.isQuickSend).length;
    if (tabId === 'favorites') return state.items.filter((i) => i.favorite && !i.isQuickSend).length;
    if (tabId === 'quick-send') return state.items.filter((i) => i.isQuickSend).length;
    return state.items.filter((i) => !i.isQuickSend && i.categoryId === tabId).length;
  }

  // ── Apply Tokens & Exact Slint Geometry ────────────────────────────────────
  function computeShelfGeometry(cardCount) {
    const t = state.tokens;
    const tier = D.SHELF_TIERS[t.shelfTier] || D.SHELF_TIERS[2];
    const vertical = isVertical();
    const isStack = t.mode === 'stack';
    const workW = window.innerWidth;
    const workH = window.innerHeight - (t.showTaskbar ? 48 : 0);
    const workAlong = vertical ? workH : workW;
    const workDepth = vertical ? workW : workH;
    const nearOffset = t.floating ? t.edgeGap : 0;

    // Exact app.slint lines 510-635 formulas
    const rowMaxW = clamp(workAlong - 72, 320, tier.rowMaxW);
    const cardW = t.cardWidth;
    const cardH = Math.max(96, t.cardHeight + tier.rowHDelta);

    if (!vertical) {
      const compactCards = tier.compactCards;
      const compactW = compactCards * cardW + (compactCards - 1) * t.cardGap + t.panelPad * 2;
      let shelfW;
      if (isStack) {
        shelfW = cardCount <= 0
          ? Math.min(rowMaxW, Math.max(300, cardW * 1.65 + 24))
          : Math.min(rowMaxW, Math.max(260, cardCount * cardW + (cardCount - 1) * t.cardGap + t.panelPad * 2));
      } else {
        shelfW = Math.min(rowMaxW, (t.mode === 'drag' || cardCount > compactCards) ? rowMaxW : compactW);
      }
      // Chrome height scales cleanly with custom search/tab/padding tokens
      const chromeH = isStack
        ? (t.panelPad * 2 + 24 + 8)
        : (t.panelPad * 2 + t.searchHeight + 8 + t.tabHeight + 24);
      const shelfH = chromeH + cardH;
      return { width: Math.round(shelfW), height: Math.round(shelfH), cardW, cardH };
    } else {
      const sideTargetW = Math.max(168, cardW + t.panelPad * 2 + tier.sideWDelta);
      const maxSideW = Math.max(cardW + t.panelPad * 2, Math.min(workDepth - 40 - nearOffset, workDepth * 0.36));
      const sideW = clamp(Math.min(workDepth - 40 - nearOffset, maxSideW), 160, sideTargetW);
      const sideNormalL = clamp(workAlong - 72, 320, tier.sideMaxL);
      const sideL = isStack
        ? Math.min(sideNormalL, Math.max(220, 54 + Math.max(1, cardCount) * cardH + Math.max(0, cardCount - 1) * t.cardGap))
        : sideNormalL;
      return { width: Math.round(sideW), height: Math.round(sideL), cardW: sideW - t.panelPad * 2, cardH };
    }
  }

  function applyTokens() {
    const t = state.tokens;
    const root = document.documentElement.style;
    const preset = D.CARD_SIZE_PRESETS[t.cardSizePreset] || D.CARD_SIZE_PRESETS[2];

    document.body.classList.toggle('theme-light', isLight());
    document.body.classList.toggle('no-taskbar', !t.showTaskbar);
    document.body.classList.toggle('fab-left', state.labCornerLeft || t.edge === 'right');

    els.wallpaperLayer.classList.toggle('hidden', !t.showWallpaper);

    // Surface
    root.setProperty('--panel-bg-rgb', hexToRgbStr(t.panelBg));
    root.setProperty('--panel-bg-alpha', (t.panelBgAlpha / 100).toFixed(2));
    root.setProperty('--panel-blur', `${t.panelBlur}px`);
    root.setProperty('--panel-border-rgb', hexToRgbStr(t.panelBorderColor));
    root.setProperty('--panel-border-alpha', (t.panelBorderAlpha / 100).toFixed(2));
    root.setProperty('--panel-border-w', `${t.panelBorderWidth}px`);
    root.setProperty('--panel-radius', `${t.panelRadius}px`);
    root.setProperty('--panel-flare', `${t.panelFlare}px`);
    root.setProperty('--panel-pad', `${t.panelPad}px`);
    root.setProperty('--panel-shadow-blur', `${t.panelShadowBlur}px`);
    root.setProperty('--panel-shadow-alpha', (t.panelShadowAlpha / 100).toFixed(2));
    root.setProperty('--floating-gap', `${t.edgeGap}px`);

    // Cards
    const geom = computeShelfGeometry(getFilteredItems().length);
    root.setProperty('--card-w', `${t.cardWidth}px`);
    root.setProperty('--card-h', `${geom.cardH}px`);
    root.setProperty('--card-gap', `${t.cardGap}px`);
    root.setProperty('--card-radius', `${t.cardRadius}px`);
    root.setProperty('--card-pad', `${t.cardPad}px`);
    root.setProperty('--card-bg-rgb', hexToRgbStr(t.cardBg));
    root.setProperty('--card-bg-alpha', (t.cardBgAlpha / 100).toFixed(2));
    root.setProperty('--card-hover-rgb', hexToRgbStr(t.cardHoverBg));
    root.setProperty('--card-hover-alpha', (t.cardHoverBgAlpha / 100).toFixed(2));
    root.setProperty('--card-border-rgb', hexToRgbStr(t.cardBorderColor));
    root.setProperty('--card-border-alpha', (t.cardBorderAlpha / 100).toFixed(2));
    root.setProperty('--card-hover-border-alpha', (t.cardHoverBorderAlpha / 100).toFixed(2));
    root.setProperty('--card-border-w', `${t.cardBorderWidth}px`);
    root.setProperty('--card-shadow-blur', `${t.cardShadowBlur}px`);
    root.setProperty('--card-shadow-alpha', (t.cardShadowAlpha / 100).toFixed(2));
    root.setProperty('--card-focus-border', t.cardFocusColor);
    root.setProperty('--card-focus-w', `${t.cardFocusWidth}px`);

    // Typography
    root.setProperty('--font-sans', t.fontSans);
    root.setProperty('--font-mono', t.fontMono);
    root.setProperty('--body-size', `${t.bodySize}px`);
    root.setProperty('--body-line', `${t.bodyLine}px`);
    root.setProperty('--body-weight', String(t.bodyWeight));
    root.setProperty('--title-weight', String(t.titleWeight));
    root.setProperty('--body-color-rgb', hexToRgbStr(t.bodyColor));
    root.setProperty('--body-opacity', (t.bodyOpacity / 100).toFixed(2));
    root.setProperty('--letter-spacing', `${t.letterSpacing}px`);
    root.setProperty('--text-max-lines', String(t.textMaxLines));
    root.setProperty('--title-max-lines', String(t.titleMaxLines));
    root.setProperty('--label-size', `${t.labelSize}px`);
    root.setProperty('--meta-size', `${t.metaSize}px`);
    root.setProperty('--meta-color-rgb', hexToRgbStr(t.metaColor));
    root.setProperty('--meta-opacity', (t.metaOpacity / 100).toFixed(2));
    root.setProperty('--link-ink', t.linkInk);
    root.setProperty('--hint-size', `${t.hintSize}px`);

    // Icons, Buttons, Pills & Search
    root.setProperty('--footer-h', `${t.footerH}px`);
    root.setProperty('--footer-gap', `${preset.footerGap}px`);
    root.setProperty('--content-footer-gap', `${t.contentFooterGap}px`);
    root.setProperty('--meta-spacing', `${preset.metaSpacing}px`);
    root.setProperty('--link-logo-size', `${preset.linkLogo}px`);
    root.setProperty('--lock-icon-size', `${preset.lockSize}px`);
    root.setProperty('--source-icon-size', `${t.sourceIconSize}px`);
    root.setProperty('--source-icon-radius', `${(t.sourceIconSize * t.sourceIconRadiusRatio / 100).toFixed(2)}px`);
    root.setProperty('--action-btn-size', `${t.actionBtnSize}px`);
    root.setProperty('--action-icon-size', `${t.actionIconSize}px`);
    root.setProperty('--hover-scrim-alpha', (t.hoverScrimAlpha / 100).toFixed(2));
    root.setProperty('--star-on', t.starOnColor);
    root.setProperty('--star-on-media', t.starOnColor);
    root.setProperty('--tab-h', `${t.tabHeight}px`);
    root.setProperty('--tab-radius', `${t.tabRadius}px`);
    root.setProperty('--tab-pad-x', `${t.tabPadX}px`);
    root.setProperty('--tab-gap', `${t.tabGap}px`);
    root.setProperty('--tab-font-size', `${t.tabFontSize}px`);
    root.setProperty('--tab-font-weight', String(t.tabFontWeight));
    root.setProperty('--tab-count-size', `${t.tabCountSize}px`);
    root.setProperty('--tab-bg', t.tabBg);
    root.setProperty('--tab-active-bg', t.tabActiveBg);
    root.setProperty('--tab-active-fg', t.tabActiveFg);
    root.setProperty('--search-h', `${t.searchHeight}px`);
    root.setProperty('--search-font-size', `${t.searchFontSize}px`);

    // Media & Kinds
    root.setProperty('--img-fit', t.imageFit);
    root.setProperty('--img-inset', `${t.imageInset}px`);
    root.setProperty('--img-inner-radius', `${t.imageInnerRadius}px`);
    root.setProperty('--photo-scrim-opacity', (t.photoScrimOpacity / 100).toFixed(2));
    root.setProperty('--link-scrim-opacity', (t.linkScrimOpacity / 100).toFixed(2));
    root.setProperty('--play-badge-size', `${t.playBadgeSize}px`);
    root.setProperty('--play-badge-alpha', (t.playBadgeAlpha / 100).toFixed(2));
    root.setProperty('--file-glyph-size', `${t.fileGlyphSize}px`);
    root.setProperty('--file-glyph-alpha', (t.fileGlyphAlpha / 100).toFixed(2));
    root.setProperty('--file-glow-alpha', (t.fileGlowAlpha / 100).toFixed(2));
    root.setProperty('--color-hex-delta', `${t.colorHexDelta}px`);
    root.setProperty('--secret-dots-spacing', `${t.secretDotsSpacing}px`);

    // Preview & Anim & Wallpaper
    root.setProperty('--preview-gap', `${t.previewGap}px`);
    root.setProperty('--preview-radius', `${t.previewRadius}px`);
    root.setProperty('--preview-pad', `${t.previewPad}px`);
    root.setProperty('--preview-media-radius', `${t.previewMediaRadius}px`);
    root.setProperty('--preview-body-size', `${t.previewBodySize}px`);
    root.setProperty('--preview-max-h', `${t.previewMaxHeight}px`);
    root.setProperty('--anim-med', `${t.animDuration}ms`);
    root.setProperty('--wallpaper-dim', (t.wallpaperDim / 100).toFixed(2));
    root.setProperty('--wallpaper-blur', `${t.wallpaperBlur}px`);

    // Anchor orientation & shell size
    els.shelfAnchor.className = `shelf-anchor edge-${t.edge}${t.floating ? ' floating' : ''}${isVertical() ? ' vertical' : ''}${state.shelfOpen ? '' : ' shelf-closed'}`;
    els.notchShell.style.width = `${geom.width}px`;
    els.notchShell.style.height = `${geom.height}px`;

    // Concave flares SVG for docked mode
    els.flareStart.innerHTML = I.flare(t.edge, 'start');
    els.flareEnd.innerHTML = I.flare(t.edge, 'end');

    // Preview panel width matches notch width on top/bottom, or 420px beside left/right
    els.previewPanel.style.width = isVertical()
      ? `${Math.min(440, Math.max(260, window.innerWidth - geom.width - 64))}px`
      : `${geom.width}px`;

    // Update diff badge
    const diffCount = countModifiedTokens();
    els.labDiffBadge.textContent = String(diffCount);
    els.labDiffBadge.classList.toggle('has-diff', diffCount > 0);
  }

  function countModifiedTokens() {
    let n = 0;
    for (const k of Object.keys(D.SLINT_DEFAULTS)) {
      if (state.tokens[k] !== D.SLINT_DEFAULTS[k]) n++;
    }
    return n;
  }

  // ── Render Shelf ───────────────────────────────────────────────────────────
  let activePanDrag = null;

  function renderShelf(opts) {
    const resetCardScroll = !!(opts && opts.resetScroll);
    const prevCards = document.getElementById('cardsScroller');
    const savedCardLeft = prevCards && !resetCardScroll ? prevCards.scrollLeft : 0;
    const savedCardTop = prevCards && !resetCardScroll ? prevCards.scrollTop : 0;
    const prevTabs = document.getElementById('tabScrollTrack');
    const savedTabLeft = prevTabs ? prevTabs.scrollLeft : 0;

    applyTokens();

    if (state.showAbout) {
      els.notchBody.innerHTML = renderAboutOverlay();
      bindAboutEvents();
      renderPreview();
      renderStatusNotch();
      return;
    }

    const t = state.tokens;
    const isStack = t.mode === 'stack';
    const items = getFilteredItems();

    let html = '<div class="shelf-main">';
    if (isStack) {
      html += renderStackHeader();
    } else {
      html += renderSearchRow();
      html += renderTabRow();
    }
    html += renderCardsRow(items);
    html += '</div>';

    els.notchBody.innerHTML = html;

    const nextCards = document.getElementById('cardsScroller');
    if (nextCards) {
      nextCards.scrollLeft = savedCardLeft;
      nextCards.scrollTop = savedCardTop;
    }
    const nextTabs = document.getElementById('tabScrollTrack');
    if (nextTabs) {
      nextTabs.scrollLeft = savedTabLeft;
    }

    renderToastInShelf();
    bindShelfEvents(items);
    updateScrollFades();
    renderPreview();
    renderStatusNotch();
  }

  function renderStackHeader() {
    const vert = isVertical();
    return `
      <div class="stack-mode-header">
        <div class="stack-mode-left">
          ${I.stack()}
          <span class="stack-mode-title">Paste Stack</span>
          ${state.stackIds.length > 0 ? `<span class="stack-mode-badge">${state.stackIds.length}</span>` : ''}
        </div>
        <div class="stack-mode-actions">
          <button class="stack-pause-btn" id="stackPauseBtn" title="Pause paste stack">
            ${I.pause()}
            ${vert ? '' : '<span>Pause</span>'}
          </button>
          <button class="stack-clear-btn" id="stackClearBtn" title="Clear paste stack">
            ${I.close()}
          </button>
        </div>
      </div>
    `;
  }

  function renderSearchRow() {
    const jumpCat = findSearchJumpCategory();
    const selCount = state.selectedIds.length;
    const vert = isVertical();
    const s = state.sendStatus;

    let sendPillHtml = '';
    if (s.active && state.tokens.mode === 'normal' && !vert) {
      sendPillHtml = renderSendStatusPill(s);
    }

    let stackPillHtml = '';
    if (state.stackIds.length > 0 && state.tokens.mode === 'normal') {
      stackPillHtml = `
        <div class="stack-pill-wrap">
          <button class="stack-arm-btn${state.stackArmed ? ' armed' : ''}" id="headerStackArmBtn" title="Toggle Paste Stack mode (Alt+S)">
            ${I.stack()}
            <span class="count">${state.stackIds.length}</span>
            <span>${state.stackArmed ? 'Armed' : 'Stack'}</span>
          </button>
          <button class="stack-clear-btn" id="headerStackClearBtn" title="Clear paste stack">${I.close()}</button>
        </div>
      `;
    }

    return `
      <div class="search-row">
        <div class="search-box">
          <span class="search-icon">${I.search()}</span>
          <input
            type="text"
            class="search-input"
            id="shelfSearchInput"
            placeholder="Search"
            value="${esc(state.searchQuery)}"
            autocomplete="off"
          />
          ${jumpCat ? `
            <button class="search-jump-chip" id="searchJumpBtn" data-cat="${esc(jumpCat.id)}">
              <span>${esc(jumpCat.name)}</span>
              <span class="kbd">Tab</span>
            </button>
          ` : ''}
          ${state.searchQuery ? `<button class="search-clear-btn" id="searchClearBtn" title="Clear search">${I.close()}</button>` : ''}
        </div>

        ${selCount > 1 && state.tokens.mode === 'normal' ? `
          <div class="copy-n-pill">
            <button class="copy-n-action" id="copyMultiBtn">${I.copy()}<span>Copy ${selCount}</span></button>
            <button class="copy-n-clear" id="clearMultiBtn" title="Clear selection">${I.close()}</button>
          </div>
        ` : ''}

        ${sendPillHtml}
        ${stackPillHtml}

        ${state.tokens.mode === 'normal' ? `
          <button class="header-icon-btn new-clip" id="newClipBtn" title="New clip (Ctrl+N)">${I.plus()}</button>
        ` : ''}
        <button class="header-icon-btn about" id="aboutBtn" title="About Slipstream">${I.info()}</button>
      </div>
      ${s.active && state.tokens.mode === 'normal' && vert ? `<div style="display:flex;justify-content:flex-end;margin-bottom:8px;">${renderSendStatusPill(s)}</div>` : ''}
    `;
  }

  function renderSendStatusPill(s) {
    const closable = s.isError || !s.finished;
    const cls = `send-status-pill${closable ? ' closable' : ''}${s.isError ? ' is-error' : ''}${s.isDone ? ' is-done' : ''}`;
    let glyph = '';
    if (s.isDone) {
      glyph = `<span class="send-glyph is-done">${I.check({ className: 'inner' })}</span>`;
    } else if (s.isError) {
      glyph = `<span class="send-glyph is-error">!</span>`;
    } else {
      const dash = 62.83;
      const offset = dash * (1 - clamp(s.progress, 0.05, 0.99));
      glyph = `
        <span class="send-glyph">
          <svg class="ring" viewBox="0 0 24 24">
            <circle cx="12" cy="12" r="10" fill="none" stroke="var(--chip-hover)" stroke-width="2.4"/>
            <circle cx="12" cy="12" r="10" fill="none" stroke="var(--accent)" stroke-width="2.4" stroke-linecap="round"
              stroke-dasharray="${dash}" stroke-dashoffset="${offset}" transform="rotate(-90 12 12)"/>
          </svg>
          ${I.send({ className: 'inner' })}
        </span>
      `;
    }
    return `
      <div class="${cls}">
        ${glyph}
        <span class="label">${esc(s.stateLabel)}</span>
        ${closable ? `<button class="stack-clear-btn" id="dismissSendBtn" style="width:18px;height:18px;">${I.close()}</button>` : ''}
      </div>
    `;
  }

  function renderTabRow() {
    const vert = isVertical();
    const showFilters = state.filterMode && state.tokens.mode !== 'drag';
    const favCount = countForTab('favorites');
    const qsCount = countForTab('quick-send');
    const allCount = countForTab('history');

    const favChip = `
      <button class="pill-chip icon-only${favCount <= 0 ? ' round' : ''}${state.activeTabId === 'favorites' ? ' active' : ''}" data-tab="favorites" title="Favorites">
        ${I.star(state.activeTabId === 'favorites')}
        ${favCount > 0 ? `<span class="pill-count">${favCount}</span>` : ''}
      </button>
    `;

    const gridChip = `
      <button class="pill-chip icon-only round${showFilters ? ' active' : ''}" id="filterToggleBtn" title="${showFilters ? 'Close type filters' : 'Filter by type'}">
        ${I.grid()}
      </button>
    `;

    const qsChip = !showFilters ? `
      <button class="pill-chip ${vert ? 'icon-only round' : 'quick-send-text'}${state.activeTabId === 'quick-send' ? ' active' : ''}" data-tab="quick-send" title="Quick Send">
        ${I.send()}
        ${vert ? '' : `<span>Quick Send</span><span class="pill-count">${qsCount}</span>`}
      </button>
    ` : '';

    const typeFilters = [
      { id: 'all', label: 'All' },
      { id: 'text', label: 'Text' },
      { id: 'image', label: 'Images' },
      { id: 'video', label: 'Videos' },
      { id: 'link', label: 'Links' },
      { id: 'color', label: 'Colors' },
      { id: 'file', label: 'Files' },
      { id: 'secret', label: 'Secrets' },
    ];

    const collectionChips = showFilters
      ? typeFilters.map((f) => `
          <button class="pill-chip${state.activeTypeFilter === f.id ? ' active' : ''}" data-type-filter="${f.id}">
            <span>${f.label}</span>
          </button>
        `).join('')
      : `
          <button class="pill-chip${state.activeTabId === 'history' ? ' active' : ''}" data-tab="history">
            <span>All</span>
            <span class="pill-count">${allCount}</span>
          </button>
          ${state.categories.map((cat) => {
            const cnt = countForTab(cat.id);
            const c = D.resolveCategoryPillColors(cat.colorHex, isLight());
            const styleAttr = c
              ? ` style="--pill-custom-bg:${c.bg};--pill-custom-hover:${c.hover};--pill-custom-fg:${c.fg};--pill-custom-count:${c.count};"`
              : '';
            const active = state.activeTabId === cat.id;
            return `
              <button class="pill-chip${active ? ' active' : ''}${c ? ' has-custom-color' : ''}"
                data-tab="${esc(cat.id)}" data-cat-pill="${esc(cat.id)}" draggable="true"${styleAttr}>
                ${cat.privateCat ? I.lock({ className: 'pill-lock' }) : ''}
                <span>${esc(cat.name)}</span>
                <span class="pill-count">${cnt}</span>
              </button>
            `;
          }).join('')}
        `;

    const addControl = !showFilters ? (
      state.addingCategory
        ? `
          <div class="add-cat-input-pill" id="addCatBox">
            <input type="text" id="newCatInput" placeholder="Category name" value="${esc(state.newCategoryName)}" />
            <button class="add-cat-mini-btn confirm" id="confirmCatBtn" title="Create">${I.check()}</button>
            <button class="add-cat-mini-btn cancel" id="cancelCatBtn" title="Cancel">${I.close()}</button>
          </div>
        `
        : `<button class="pill-chip icon-only round" id="addCatBtn" title="Add collection">${I.plus()}</button>`
    ) : '';

    if (vert) {
      // Exact Left/Right 2-row layout (app.slint: grid, quick-send, star on row 1 + pinned "+"; All & collections scrolling on row 2)
      return `
        <div class="tab-viewport">
          <div class="tab-rows-vertical">
            <div class="tab-upper-row">
              <div class="tab-upper-lead">
                ${gridChip}
                ${qsChip}
                ${favChip}
              </div>
              <div>${addControl}</div>
            </div>
            <div class="tab-lower-row">
              <div class="tab-scroll-track" id="tabScrollTrack">${collectionChips}</div>
              <div class="tab-fade-left" id="tabFadeLeft"></div>
              <div class="tab-fade-right" id="tabFadeRight"></div>
            </div>
          </div>
        </div>
      `;
    }

    // Exact Top/Bottom 1-row layout (star first, grid, quick-send, All, collections, inline or pinned "+")
    return `
      <div class="tab-viewport">
        <div class="tab-row-single" id="tabRowSingle">
          <div class="tab-scroll-track" id="tabScrollTrack">
            ${favChip}
            ${gridChip}
            ${qsChip}
            ${collectionChips}
            <span id="inlineAddSlot" style="display:inline-flex;flex-shrink:0;">${addControl}</span>
          </div>
          <div class="tab-fade-left" id="tabFadeLeft"></div>
          <div class="tab-fade-right" id="tabFadeRight"></div>
          <div class="tab-pinned-add" id="pinnedAddSlot" style="display:none;">${addControl}</div>
        </div>
      </div>
    `;
  }

  function renderCardsRow(items) {
    if (state.tokens.mode === 'drag') {
      return `<div class="cards-row">${renderDragDropRow()}</div>`;
    }

    const vert = isVertical();
    const showHints = (state.tokens.showPickHints || state.ctrlHeld)
      && state.tokens.mode === 'normal' && !state.showAbout && !state.preview.editing && !state.addingCategory;

    const bodyHtml = items.length === 0
      ? `
        <div class="empty-state">
          <div class="title">${state.tokens.mode === 'stack' ? 'Copy something to add to the stack' : (state.searchQuery ? 'No matching items' : 'No items yet')}</div>
          <div class="sub">${state.tokens.mode === 'stack' ? 'Paste items in order with Ctrl+V' : (state.searchQuery ? 'Try a different keyword or clear the filter.' : 'Copy something or send a file from your phone.')}</div>
        </div>
      `
      : `
        <div class="cards-scroller" id="cardsScroller">
          ${items.map((item, idx) => renderCard(item, idx, showHints && idx < 9 ? `Ctrl ${idx + 1}` : '')).join('')}
        </div>
        ${vert
          ? '<div class="cards-fade top" id="cardsFadeStart"></div><div class="cards-fade bottom" id="cardsFadeEnd"></div>'
          : '<div class="cards-fade left" id="cardsFadeStart"></div><div class="cards-fade right" id="cardsFadeEnd"></div>'
        }
        ${(state.tokens.showCardSendZone || state.draggedCardId) && state.tokens.mode === 'normal'
          ? `<div class="card-send-zone" id="cardSendZone">${renderQuickSendBox()}</div>`
          : ''}
      `;

    return `<div class="cards-row">${bodyHtml}</div>`;
  }

  function renderCard(item, idx, shortcutHint) {
    const t = state.tokens;
    const isPhotoVideo = item.kind === 'image' || item.kind === 'video';
    const isLinkPreview = item.kind === 'link' && item.linkArtwork === 'preview';
    const isMediaBg = isPhotoVideo || isLinkPreview;
    const isColor = item.kind === 'color';
    const lightSwatch = isColor && (item.swatchDarkText != null ? item.swatchDarkText : D.prefersDarkText(item.swatchColor));

    const selIdx = state.selectedIds.indexOf(item.id);
    const isSelected = selIdx >= 0;
    const selectOrder = state.selectedIds.length > 1 && isSelected ? selIdx + 1 : 0;
    const stackIdx = state.stackIds.indexOf(item.id);
    const stackOrder = stackIdx >= 0 ? stackIdx + 1 : 0;
    const isFocused = state.keyboardNav && state.focusedIndex === idx;
    const isCopied = state.copiedCardId === item.id;
    const isMenuOpen = state.ctxMenu && state.ctxMenu.type === 'card' && state.ctxMenu.id === item.id;
    const forceHover = t.forceHoverCard && idx === 1;

    const classes = [
      'shelf-card',
      isMediaBg ? 'is-media-bg' : '',
      isColor ? 'is-color' : '',
      lightSwatch ? 'light-swatch' : '',
      isSelected ? 'selected' : '',
      isFocused ? 'focused' : '',
      isMenuOpen ? 'menu-open' : '',
      forceHover ? 'force-hover' : '',
    ].filter(Boolean).join(' ');

    const bgStyle = isColor ? ` style="background:${esc(item.swatchColor)};"` : '';

    // 1. Background layers
    let bgHtml = '';
    if (isPhotoVideo) {
      bgHtml += `
        <div class="card-media-wrap"><img class="card-media-img" src="${item.thumbnail}" alt="" /></div>
        <div class="card-photo-scrim"></div>
      `;
      if (item.kind === 'video') {
        bgHtml += `<div class="card-video-play">${I.play()}</div>`;
      }
    } else if (isLinkPreview) {
      bgHtml += `
        <div class="card-media-wrap"><img class="card-media-img" src="${item.thumbnail}" alt="" /></div>
        <div class="card-link-scrim"></div>
      `;
    } else if (item.kind === 'file' && !item.secretConcealed) {
      const palette = isLight() ? D.FILE_COLORS.light : D.FILE_COLORS.dark;
      const accent = palette[item.fileFamily] || palette.other;
      const rgb = hexToRgbStr(accent);
      const glowA = (t.fileGlowAlpha / 100).toFixed(2);
      const glowMid = (t.fileGlowAlpha * 0.35 / 100).toFixed(2);
      const extLen = (item.fileExt || '').length;
      const extSizeRatio = extLen > 5 ? 0.1 : extLen > 3 ? 0.13 : 0.17;
      const preset = D.CARD_SIZE_PRESETS[t.cardSizePreset] || D.CARD_SIZE_PRESETS[2];
      bgHtml += `
        <div class="card-file-glow" style="background:radial-gradient(circle, rgba(${rgb},${glowA}) 0%, rgba(${rgb},${glowMid}) 38%, rgba(${rgb},0) 70%);"></div>
        <div class="card-file-glyph" style="color:${accent};">${I.fileGlyph(item.fileFamily || 'other', preset.glyphStroke)}</div>
        ${!item.fileFamily ? `<div class="card-file-unknown-ext" style="color:${accent};font-size:${(t.fileGlyphSize * extSizeRatio).toFixed(1)}px;">${esc(item.fileExt)}</div>` : ''}
        <div class="card-file-fade"></div>
      `;
    }

    // 2. Content block (bottom-aligned above footer, exact card.slint per-kind rules)
    let contentHtml = '';
    if (item.secretConcealed) {
      contentHtml = `
        <div class="card-secret-meta">
          ${I.lock()}
          <span class="card-secret-label">${esc(item.secretLabel || 'Secret')}</span>
        </div>
        ${item.customTitle
          ? `<div class="card-secret-title">${esc(item.customTitle)}</div>`
          : `<div class="card-secret-dots">••••••••••••</div>`}
      `;
    } else if (isPhotoVideo) {
      if (item.customTitle) {
        contentHtml = `<div class="card-media-title">${esc(item.customTitle)}</div>`;
      }
    } else if (isLinkPreview) {
      const linkTitle = item.customTitle || item.subtitle || item.title || 'Home page';
      contentHtml = `<div class="card-media-title">${esc(linkTitle)}</div>`;
    } else if (item.kind === 'link') {
      const logo = item.linkArtwork === 'favicon' && item.thumbnail
        ? `<img src="${item.thumbnail}" alt="" />`
        : I.globe();
      const domain = item.hasRich ? `${item.title} · Rich` : item.title;
      const hasTitle = !!(item.customTitle || item.subtitle);
      const titleText = item.customTitle || item.subtitle || 'Home page';
      contentHtml = `
        <div class="card-link-meta">
          <span class="card-link-logo">${logo}</span>
          <span class="card-link-domain">${esc(domain)}</span>
        </div>
        <div class="card-link-title${hasTitle ? '' : ' fallback'}">${esc(titleText)}</div>
      `;
    } else if (item.kind === 'file') {
      const palette = isLight() ? D.FILE_COLORS.light : D.FILE_COLORS.dark;
      const accent = palette[item.fileFamily] || palette.other;
      // card.slint line 415: Theme.is-light ? root.file-accent : root.file-accent.brighter(0.12)
      const extColor = isLight() ? accent : D.brightenHex(accent, 0.12);
      contentHtml = `
        <div class="card-file-meta">
          <span class="card-file-ext" style="color:${extColor};">${esc(item.fileExt)}</span>
          ${item.sizeText ? `<span class="card-file-size"> · ${esc(item.sizeText)}</span>` : ''}
        </div>
        <div class="card-file-name${item.customTitle ? ' is-custom-title' : ''}">${esc(item.customTitle || item.title)}</div>
      `;
    } else if (isColor) {
      const mainInk = lightSwatch ? '#111113' : '#ffffff';
      const subInk = lightSwatch ? '#000000a6' : '#ffffffd0';
      const rgbStr = D.colorFormats(item.swatchColor)[1].value;
      const subText = item.customTitle ? item.title : (t.colorShowRgb ? (item.subtitle || rgbStr) : '');
      contentHtml = `
        ${subText ? `<div class="card-color-sub${item.customTitle ? ' is-mono' : ''}" style="color:${subInk};">${esc(subText)}</div>` : ''}
        <div class="card-color-main${item.customTitle ? ' is-custom-title' : ''}" style="color:${mainInk};">${esc(item.customTitle || item.title)}</div>
      `;
    } else {
      // Plain / rich / JSON text (no generic "Text" label by default in current HEAD card.slint; toggleable in Lab!)
      const kicker = t.showTextTypeLabel
        ? `<div class="card-type-kicker">${item.hasRich ? 'Rich text' : item.isCode ? 'Code' : 'Text'}</div>`
        : '';
      const textVal = item.customTitle || item.bodyText || '';
      contentHtml = `
        ${kicker}
        <div class="card-body-text${item.customTitle ? ' is-custom-title' : ''}">${esc(textVal)}</div>
      `;
    }

    // 3. Footer (source icon + time/TTL + shortcut hint or Kept badge)
    let sourceBadgeHtml = '';
    if (item.sourceGlyph === 'clipboard') {
      const color = isColor ? (lightSwatch ? '#000000a6' : '#ffffffd0') : isMediaBg ? '#ffffffd9' : 'var(--card-meta)';
      sourceBadgeHtml = `<span class="card-source-badge glyph" style="color:${color};">${I.clipboard(1.1)}</span>`;
    } else if (item.sourceGlyph === 'phone') {
      const color = isColor ? (lightSwatch ? '#000000a6' : '#ffffffd0') : isMediaBg ? '#ffffffd9' : 'var(--card-meta)';
      sourceBadgeHtml = `<span class="card-source-badge glyph" style="color:${color};">${I.phone()}</span>`;
    } else {
      sourceBadgeHtml = `<span class="card-source-badge" style="background:${esc(item.sourceBadgeColor || '#3a3a42')};">${esc(item.sourceMonogram || 'Cl')}</span>`;
    }

    const timeText = !item.ttlText
      ? item.relativeTime
      : (item.hasLibraryCopy ? `Saved · ${item.ttlText}` : item.ttlText);
    const urgentCls = item.ttlText && item.ttlUrgent && !isColor ? ' urgent' : '';

    let rightFooterBadge = '';
    if (shortcutHint) {
      rightFooterBadge = `<span class="card-hint-pill">${esc(shortcutHint)}</span>`;
    } else if (item.secretConcealed && item.secretKept) {
      rightFooterBadge = `<span class="card-kept-pill">Kept</span>`;
    }

    // 4. Resting corner shade + top-left badges + hover bar (Delete left, Eye + Star/Save right)
    const showRestingShade = isMediaBg && ((item.favorite && !item.isQuickSend) || (item.isQuickSend && item.showSaveButton && item.saveState));
    const eyeSolo = item.isQuickSend && !item.showSaveButton;

    let topBadges = '';
    if (selectOrder > 0 || stackOrder > 0 || isCopied) {
      topBadges = `<div class="card-top-badges">
        ${selectOrder > 0 ? `<span class="select-order-badge">${selectOrder}</span>` : ''}
        ${stackOrder > 0 ? `<span class="stack-order-badge">#${stackOrder}</span>` : ''}
        ${isCopied ? `<span class="copied-badge">${I.check()}Copied</span>` : ''}
      </div>`;
    }

    let rightTopBtn = '';
    if (item.isQuickSend && item.showSaveButton) {
      const icon = item.saveState === 'saved' ? I.check() : I.save();
      rightTopBtn = `
        <button class="card-action-btn save-btn${item.saveState ? ' has-state' : ''}" data-action="save" data-id="${esc(item.id)}" title="${item.saveState === 'saved' ? 'Saved to PC' : 'Save to PC'}">
          ${icon}
        </button>
      `;
    } else if (!item.isQuickSend) {
      rightTopBtn = `
        <button class="card-action-btn star-btn${item.favorite ? ' is-fav' : ''}" data-action="fav" data-id="${esc(item.id)}" title="${item.favorite ? 'Remove from favorites' : 'Add to favorites'}">
          ${I.star(item.favorite)}
        </button>
      `;
    }

    return `
      <div class="${classes}" data-card-id="${esc(item.id)}" data-card-idx="${idx}" draggable="true"${bgStyle}>
        ${bgHtml}
        <div class="card-content">${contentHtml}</div>
        <div class="card-footer">
          ${sourceBadgeHtml}
          <span class="card-meta-time${urgentCls}">${esc(timeText)}</span>
          ${rightFooterBadge}
        </div>
        ${showRestingShade ? '<div class="card-corner-shade"></div>' : ''}
        ${topBadges}
        <div class="card-hover-band">
          <button class="card-action-btn delete-btn" data-action="delete" data-id="${esc(item.id)}" title="Delete">${I.trash()}</button>
          <button class="card-action-btn eye-btn${eyeSolo ? ' solo' : ''}" data-action="preview" data-id="${esc(item.id)}" title="${item.secretConcealed ? 'Reveal secret (Space)' : 'Preview (Space)'}">${I.eye()}</button>
        </div>
        ${rightTopBtn}
        <div class="card-border-ring"></div>
        ${isSelected || isFocused ? '<div class="card-focus-keyline"></div>' : ''}
      </div>
    `;
  }

  function renderDragDropRow() {
    return `
      <div class="drag-drop-row">
        <div class="drop-zone" id="dropZoneBox">
          ${I.fileDrop()}
          <div class="dz-title">Drop files here</div>
          <div class="dz-sub">Or drop onto a collection above</div>
        </div>
        ${renderQuickSendBox()}
      </div>
    `;
  }

  function renderQuickSendBox() {
    const selDev = state.devices.find((d) => d.selected && d.sendable) || state.devices[0];
    return `
      <div class="quick-send-box" id="quickSendBox">
        <div class="qs-icon-circle">${I.send()}</div>
        <div class="qs-title">Quick Send</div>
        <div class="qs-sub">to ${esc(selDev ? selDev.alias : 'Pixel 8')}</div>
        <div class="qs-devices">
          ${state.devices.map((d) => `
            <button class="device-dot${d.selected ? ' selected' : ''}${d.online ? ' online' : ''}${!d.sendable ? ' offline' : ''}"
              data-device-id="${esc(d.id)}" title="${esc(d.alias)}${d.online ? ' (Online)' : ' (Offline)'}">
              ${d.deviceType === 'mobile' ? I.phone() : I.laptop()}
            </button>
          `).join('')}
        </div>
      </div>
    `;
  }

  function renderAboutOverlay() {
    return `
      <div class="about-overlay">
        <div class="about-left">
          <div class="about-brand">
            <img src="./slipstream-icon.png" alt="Slipstream" />
            <div>
              <h2>Slipstream Shelf</h2>
              <p>Version 0.1.2 · MIT / Apache-2.0 · HTML Visual Lab</p>
            </div>
          </div>
          <p class="about-desc">Local clipboard shelf, category organizer, and AirDrop-style Quick Send for your desktop and phone. Clipboard history stays strictly on this PC.</p>
          <div class="about-kbd">←/→ Navigate · Space Preview · Enter Copy · Ctrl+Click Multi-select · Esc Close</div>
        </div>
        <div class="about-divider"></div>
        <div class="about-slint-card">
          <div class="about-slint-pill">${I.slintBadge()}</div>
          <div style="font-size:10px;color:var(--ink-2);text-align:center;">1:1 Visual Replica of Slint UI</div>
        </div>
        <button class="about-close" id="closeAboutBtn" title="Close">${I.close()}</button>
      </div>
    `;
  }

  function renderToastInShelf() {
    const existing = els.notchBody.querySelector('.shelf-toast');
    if (existing) existing.remove();
    if (!state.toast) return;
    const t = state.toast;
    const icon = t.kind === 'success' ? I.check() : t.kind === 'deleted' ? I.trash() : t.kind === 'error' ? I.alert() : '';
    const el = document.createElement('div');
    el.className = `shelf-toast${icon ? ' has-icon' : ''}${t.action ? ' has-action' : ''}${t.kind === 'error' ? ' error' : ''}`;
    el.innerHTML = `
      ${icon}
      <span>${esc(t.text)}</span>
      ${t.action ? `<span class="t-div"></span><button class="t-action" id="toastActionBtn">${esc(t.action)}</button>` : ''}
    `;
    els.notchBody.appendChild(el);
    const btn = el.querySelector('#toastActionBtn');
    if (btn && t.onAction) {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        t.onAction();
        state.toast = null;
        renderToastInShelf();
      });
    }
  }

  // ── Render Attached Preview Panel (preview.slint) ──────────────────────────
  function renderPreview() {
    const p = state.preview;
    if (!p.open || !state.shelfOpen || state.showAbout) {
      els.previewPanel.style.display = 'none';
      return;
    }

    const item = state.items.find((i) => i.id === p.itemId);
    if (!item && !p.editIsNew) {
      els.previewPanel.style.display = 'none';
      return;
    }

    els.previewPanel.style.display = 'flex';

    // Edit Mode (New clip / Edit clip / Rename — exact preview.slint lines 850-1077)
    if (p.editing) {
      const bodyEditable = p.editIsNew || (!item.secretConcealed && (item.kind === 'text' || item.kind === 'link'));
      const kindLabel = p.editIsNew ? 'New clip' : bodyEditable ? 'Edit clip' : 'Rename';
      let renameContextHtml = '';
      if (!bodyEditable && item) {
        if (item.secretConcealed) {
          renameContextHtml = `<div style="padding:12px;border-radius:10px;background:var(--card-surface-subtle);border:1px solid var(--card-border);font-size:12px;color:var(--ink-2);">The protected contents stay sealed. Only the title changes.</div>`;
        } else if (item.kind === 'image' || item.kind === 'video') {
          renameContextHtml = `<div class="preview-media-box" style="max-height:200px;"><img src="${item.thumbnail}" alt="" /></div>`;
        } else if (item.kind === 'color') {
          renameContextHtml = `
            <div style="display:flex;align-items:center;gap:12px;">
              <div style="width:84px;height:64px;border-radius:10px;background:${esc(item.swatchColor)};border:1px solid var(--preview-swatch-border);"></div>
              <div>
                <div style="font-family:var(--font-mono);font-size:13px;font-weight:600;color:var(--ink);">${esc(item.title)}</div>
                <div style="font-size:11px;color:var(--ink-2);margin-top:3px;">Color swatch</div>
              </div>
            </div>
          `;
        } else if (item.kind === 'file') {
          const palette = isLight() ? D.FILE_COLORS.light : D.FILE_COLORS.dark;
          const accent = palette[item.fileFamily] || palette.other;
          renameContextHtml = `
            <div style="display:flex;align-items:center;gap:12px;padding:12px;border-radius:10px;background:var(--card-surface-subtle);border:1px solid var(--card-border);">
              <div style="width:40px;height:40px;color:${accent};flex-shrink:0;">${I.fileGlyph(item.fileFamily || 'other', 1.6)}</div>
              <div style="min-width:0;">
                <div style="font-size:12.5px;font-weight:600;color:var(--ink);">${esc(item.title)}</div>
                ${item.sizeText ? `<div style="font-size:11px;color:var(--ink-2);margin-top:2px;">${esc(item.sizeText)}</div>` : ''}
              </div>
            </div>
          `;
        }
      }
      els.previewPanel.innerHTML = `
        <div class="preview-header">
          <div class="preview-chips">
            <span class="preview-chip primary">${kindLabel}</span>
            ${!p.editIsNew ? `<span class="preview-chip">${esc(item.secretConcealed ? (item.secretLabel || 'Secret') : capitalize(item.kind))}</span>` : ''}
          </div>
          <div class="preview-actions">
            <button class="preview-btn icon-only" id="prevCloseBtn" title="Cancel">${I.close()}</button>
          </div>
        </div>
        <div class="preview-body">
          <input type="text" class="preview-editor-title" id="prevEditTitle" placeholder="Add a title" value="${esc(p.editTitle)}" />
          ${bodyEditable
            ? `<textarea class="preview-editor-body" id="prevEditBody" placeholder="${!p.editIsNew && item.kind === 'link' ? 'https://…' : 'Write or paste clip text…'}">${esc(p.editBody)}</textarea>`
            : renameContextHtml}
        </div>
        <div class="preview-editor-footer">
          <span class="preview-editor-hint">${bodyEditable ? 'Ctrl+S / Ctrl+Enter to save · Esc to cancel' : 'Enter or Ctrl+S to save · Esc to cancel'}</span>
          <div style="display:flex;gap:6px;">
            <button class="footer-btn" id="prevEditCancel">Cancel</button>
            <button class="footer-btn primary" id="prevEditSave">Save</button>
          </div>
        </div>
      `;
      bindPreviewEvents(item);
      return;
    }

    // View Mode (exact preview_view.rs build_request header chips & actions)
    const typeLabel = item.secretConcealed
      ? (item.secretLabel || 'Secret')
      : item.isSvg ? 'SVG' : capitalize(item.kind);

    let dimsChip = item.dimsText || '';
    let sizeChip = item.sizeText || '';
    if (item.secretConcealed) {
      dimsChip = item.customTitle || '';
      sizeChip = item.secretKept ? 'Kept' : (item.ttlText || '');
    } else if (item.kind === 'color') {
      dimsChip = item.title;
      sizeChip = '';
    } else if (item.kind === 'link') {
      dimsChip = item.title;
      sizeChip = '';
    } else if (item.kind === 'text' && !item.isSvg) {
      const txt = item.bodyText || '';
      const lineCnt = txt.split('\n').length;
      const charCnt = txt.length;
      dimsChip = `${lineCnt} ${lineCnt === 1 ? 'line' : 'lines'}`;
      sizeChip = `${charCnt.toLocaleString()} ${charCnt === 1 ? 'character' : 'characters'}`;
    }

    const chips = [
      `<span class="preview-chip primary">${esc(typeLabel)}</span>`,
      item.hasRich && item.richLabel ? `<span class="preview-chip emphasized">${esc(item.richLabel)}</span>` : '',
      dimsChip ? `<span class="preview-chip">${esc(dimsChip)}</span>` : '',
      item.durationText ? `<span class="preview-chip">${esc(item.durationText)}</span>` : '',
      sizeChip ? `<span class="preview-chip">${esc(sizeChip)}</span>` : '',
    ].filter(Boolean).join('');

    const isFileBacked = item.kind === 'image' || item.kind === 'video' || item.kind === 'file';
    const canOpen = !item.secretConcealed && (item.kind === 'link' || isFileBacked);
    const canReveal = !item.secretConcealed && isFileBacked;
    const panelW = els.previewPanel.offsetWidth || 920;

    let titleAboveHtml = '';
    const displayTitle = item.customTitle || (isFileBacked ? item.title : '');
    if (displayTitle && item.kind !== 'link' && !item.secretConcealed) {
      titleAboveHtml = `
        <div class="preview-title-row" id="prevTitleRow" title="Click to rename">
          <span>${esc(displayTitle)}</span>
          ${I.edit()}
        </div>
      `;
    }

    let bodyHtml = '';
    if (item.secretConcealed) {
      if (!p.secretRevealed) {
        bodyHtml = `
          <div class="preview-secret-locked">
            <div class="secret-lock-circle">${I.lock()}</div>
            <div style="font-size:13.5px;font-weight:600;color:var(--ink);">${esc(item.customTitle || item.secretLabel || 'Secret')}</div>
            <div style="font-size:11.5px;color:var(--ink-2);">${item.protectedFile ? 'Protected file · Verify to open' : 'Protected · Verify to reveal'}</div>
            <button class="secret-reveal-btn" id="prevRevealSecretBtn">${I.lock()}<span>${item.protectedFile ? 'Open' : 'Reveal'}</span></button>
          </div>
        `;
      } else {
        bodyHtml = `
          <div class="secret-revealed-box">${esc(item.bodyText)}</div>
          <div class="secret-countdown-bar">
            ${I.lock()}
            <span style="flex:1;" id="secretCountdownTxt">Hides in ${p.secretCountdown}s</span>
            <button class="preview-btn" id="prevHideSecretBtn" style="height:22px;color:var(--ink-2);">Hide</button>
          </div>
        `;
      }
    } else if (item.kind === 'image') {
      bodyHtml = `
        <div class="preview-media-box" id="prevMediaBox" style="cursor:${p.zoom > 1 ? 'grab' : 'zoom-in'};">
          <img src="${item.thumbnail}" id="prevMediaImg" style="transform:translate(${p.panX}px, ${p.panY}px) scale(${p.zoom});" alt="" />
          ${p.zoom > 1 ? `<span class="preview-zoom-hint">${Math.round(p.zoom * 100)}% · Scroll to zoom</span>` : ''}
        </div>
      `;
    } else if (item.kind === 'video') {
      const totalSec = 83;
      const curSec = Math.round(p.videoProgress * totalSec);
      const fmt = (s) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
      const isUnsup = p.videoState === 'unsupported';
      const isLoading = p.videoState === 'loading';
      bodyHtml = `
        <div class="preview-media-box" id="prevVideoBox">
          <img src="${item.thumbnail}" alt="" />
          ${isUnsup ? `
            <div class="video-unsupported-box">
              <div>This video can't play here</div>
              <button class="video-unsupported-btn" id="prevVideoOpenExt">${I.open()}<span>Open in player</span></button>
            </div>
          ` : isLoading ? `
            <div class="video-loading-dots"><span></span><span></span><span></span></div>
          ` : (!p.videoPlaying ? `<button class="video-play-center" id="prevVideoCenterPlay" title="Play">${I.play()}</button>` : '')}
          ${!isUnsup && (p.videoStarted || p.videoPlaying) ? `
            <div class="video-bar">
              <button class="video-ctrl-btn" id="prevVideoToggle">${p.videoPlaying ? I.pause() : I.play()}</button>
              <span class="video-time">${fmt(curSec)}</span>
              <div class="video-seek" id="prevVideoSeek">
                <div class="video-seek-track"><div class="video-seek-fill" style="width:${(p.videoProgress * 100).toFixed(1)}%;"></div></div>
              </div>
              <span class="video-time total">${item.durationText || '1:23'}</span>
              <button class="video-ctrl-btn" id="prevVideoMute">${I.volume(p.videoMuted)}</button>
            </div>
          ` : ''}
        </div>
      `;
    } else if (item.kind === 'color') {
      const rows = D.colorFormats(item.swatchColor);
      bodyHtml = `
        <div class="preview-color-swatch" style="background:${esc(item.swatchColor)};"></div>
        <div class="preview-color-rows">
          ${rows.map((r) => `
            <div class="preview-color-row" data-copy-val="${esc(r.value)}" title="Click to copy ${r.label}">
              <span class="lbl">${r.label}</span>
              <span class="val">${esc(r.value)}</span>
            </div>
          `).join('')}
        </div>
      `;
    } else if (item.isSvg) {
      bodyHtml = `
        <div class="preview-svg-plate">${item.bodyText}</div>
        <div style="font-size:11px;font-weight:600;color:var(--ink-2);">Markup</div>
        <div class="preview-text-scroll mono">${esc(item.bodyText)}</div>
      `;
    } else if (item.kind === 'link' && item.linkArtwork === 'preview') {
      bodyHtml = `
        <div class="preview-title-row" id="prevTitleRow" style="font-size:14px;">
          <span>${esc(item.customTitle || item.subtitle || item.title)}</span>
          ${I.edit()}
        </div>
        <div class="preview-media-box" style="max-height:220px;min-height:130px;">
          <img src="${item.thumbnail}" style="object-fit:cover;" alt="" />
        </div>
        ${item.linkDescription ? `<div class="preview-link-desc">${esc(item.linkDescription)}</div>` : ''}
        <div class="preview-link-url">${esc(item.linkUrl || ('https://' + item.title))}</div>
      `;
    } else if (item.kind === 'link') {
      const logo = item.linkArtwork === 'favicon' && item.thumbnail
        ? `<img src="${item.thumbnail}" alt="" />` : I.globe();
      const linkTitle = item.customTitle || item.subtitle || item.title;
      bodyHtml = `
        <div class="preview-link-compact-head">
          <div class="logo">${logo}</div>
          <div style="flex:1;min-width:0;">
            <div class="preview-title-row" id="prevTitleRow" style="font-size:14px;">
              <span>${esc(linkTitle)}</span>
              ${I.edit()}
            </div>
            ${item.title !== linkTitle ? `<div style="font-size:12px;color:var(--ink-2);">${esc(item.title)}</div>` : ''}
          </div>
        </div>
        ${item.linkDescription ? `<div class="preview-link-desc">${esc(item.linkDescription)}</div>` : ''}
        <div class="preview-link-url">${esc(item.linkUrl || ('https://' + item.title))}</div>
      `;
    } else if (item.kind === 'file') {
      const palette = isLight() ? D.FILE_COLORS.light : D.FILE_COLORS.dark;
      const accent = palette[item.fileFamily] || palette.other;
      bodyHtml = item.bodyText
        ? `<div class="preview-text-scroll mono">${esc(item.bodyText)}</div>`
        : `
          <div style="display:flex;align-items:center;gap:12px;padding:12px;border-radius:10px;background:var(--card-surface-subtle);border:1px solid var(--card-border);">
            <div style="width:40px;height:40px;color:${accent};flex-shrink:0;">${I.fileGlyph(item.fileFamily || 'other', 1.6)}</div>
            <div style="min-width:0;">
              <div style="font-size:12.5px;font-weight:600;color:var(--ink);">${esc(item.customTitle || item.title)}</div>
              <div style="font-size:11px;color:var(--ink-2);">${esc(item.fileExt)} · ${esc(item.sizeText)}</div>
            </div>
          </div>
        `;
    } else {
      bodyHtml = `<div class="preview-text-scroll${item.isCode ? ' mono' : ''}">${esc(item.bodyText)}</div>`;
    }

    els.previewPanel.innerHTML = `
      <div class="preview-header">
        <div class="preview-chips">${chips}</div>
        <div class="preview-actions">
          <button class="preview-btn" id="prevCopyBtn">${I.copy()}<span>Copy</span></button>
          <button class="preview-btn" id="prevEditBtn">${I.edit()}<span>Edit</span></button>
          ${item.hasRich ? `<button class="preview-btn" id="prevPlainBtn">${I.clipboard(1.2)}<span>${panelW < 340 ? 'Plain text' : 'Paste as plain text'}</span></button>` : ''}
          ${canOpen ? `<button class="preview-btn" id="prevOpenBtn">${I.open()}<span>Open</span></button>` : ''}
          ${canReveal ? `<button class="preview-btn icon-only" id="prevRevealFolderBtn" title="Show in folder">${I.folder()}</button>` : ''}
          <button class="preview-btn icon-only" id="prevCloseBtn" title="Close (Space / Esc)">${I.close()}</button>
        </div>
      </div>
      ${titleAboveHtml}
      <div class="preview-body">${bodyHtml}</div>
    `;
    bindPreviewEvents(item);
  }

  function bindPreviewEvents(item) {
    const closeBtn = document.getElementById('prevCloseBtn');
    if (closeBtn) closeBtn.addEventListener('click', closePreview);

    const copyBtn = document.getElementById('prevCopyBtn');
    if (copyBtn && item) copyBtn.addEventListener('click', () => copyCard(item.id));

    const plainBtn = document.getElementById('prevPlainBtn');
    if (plainBtn && item) plainBtn.addEventListener('click', () => showToast('Copied as plain text', 'success'));

    const openBtn = document.getElementById('prevOpenBtn');
    if (openBtn && item) openBtn.addEventListener('click', () => showToast(`Opened ${item.title || item.kind}`, 'info'));

    const revealFolderBtn = document.getElementById('prevRevealFolderBtn');
    if (revealFolderBtn && item) revealFolderBtn.addEventListener('click', () => showToast(`Revealed ${item.title} in Explorer`, 'info'));

    const openExtBtn = document.getElementById('prevVideoOpenExt');
    if (openExtBtn && item) openExtBtn.addEventListener('click', () => showToast(`Opened ${item.title} in player`, 'info'));

    const editBtn = document.getElementById('prevEditBtn');
    const titleRow = document.getElementById('prevTitleRow');
    if (editBtn && item) editBtn.addEventListener('click', () => openEditor(item, false));
    if (titleRow && item) titleRow.addEventListener('click', () => openEditor(item, true));

    // Editor controls
    const cancelBtn = document.getElementById('prevEditCancel');
    const saveBtn = document.getElementById('prevEditSave');
    if (cancelBtn) cancelBtn.addEventListener('click', () => {
      if (state.preview.editIsNew) closePreview();
      else { state.preview.editing = false; renderPreview(); }
    });
    if (saveBtn) saveBtn.addEventListener('click', savePreviewEdit);

    // Color rows click to copy
    els.previewPanel.querySelectorAll('.preview-color-row').forEach((row) => {
      row.addEventListener('click', () => {
        showToast(`Copied ${row.dataset.copyVal}`, 'success');
      });
    });

    // Image wheel zoom + pan
    const mediaBox = document.getElementById('prevMediaBox');
    if (mediaBox && item && item.kind === 'image') {
      mediaBox.addEventListener('wheel', (e) => {
        e.preventDefault();
        const delta = e.deltaY < 0 ? 1.18 : 0.85;
        const next = clamp(state.preview.zoom * delta, 1, 4);
        state.preview.zoom = next;
        if (next <= 1.01) { state.preview.zoom = 1; state.preview.panX = 0; state.preview.panY = 0; }
        renderPreview();
      }, { passive: false });

      mediaBox.addEventListener('mousedown', (e) => {
        if (state.preview.zoom <= 1) return;
        activePanDrag = { sx: e.clientX, sy: e.clientY, ox: state.preview.panX, oy: state.preview.panY };
      });
    }

    // Video player simulation
    const vPlay = document.getElementById('prevVideoCenterPlay');
    const vToggle = document.getElementById('prevVideoToggle');
    const vMute = document.getElementById('prevVideoMute');
    const vSeek = document.getElementById('prevVideoSeek');
    const toggleVideo = () => {
      state.preview.videoStarted = true;
      state.preview.videoPlaying = !state.preview.videoPlaying;
      clearInterval(state.preview.videoTimer);
      if (state.preview.videoPlaying) {
        state.preview.videoTimer = setInterval(() => {
          state.preview.videoProgress += 0.012;
          if (state.preview.videoProgress >= 1) {
            state.preview.videoProgress = 0;
            state.preview.videoPlaying = false;
            clearInterval(state.preview.videoTimer);
          }
          renderPreview();
        }, 250);
      }
      renderPreview();
    };
    if (vPlay) vPlay.addEventListener('click', toggleVideo);
    if (vToggle) vToggle.addEventListener('click', toggleVideo);
    if (vMute) vMute.addEventListener('click', () => { state.preview.videoMuted = !state.preview.videoMuted; renderPreview(); });
    if (vSeek) vSeek.addEventListener('click', (e) => {
      const rect = vSeek.getBoundingClientRect();
      state.preview.videoProgress = clamp((e.clientX - rect.left) / rect.width, 0, 1);
      renderPreview();
    });

    // Secret reveal
    const revBtn = document.getElementById('prevRevealSecretBtn');
    const hideBtn = document.getElementById('prevHideSecretBtn');
    if (revBtn) revBtn.addEventListener('click', () => {
      if (item && item.protectedFile) {
        showToast(`Verified & opened ${item.customTitle || item.title}`, 'success');
        return;
      }
      state.preview.secretRevealed = true;
      state.preview.secretCountdown = 60;
      clearInterval(state.preview.secretTimer);
      state.preview.secretTimer = setInterval(() => {
        state.preview.secretCountdown--;
        if (state.preview.secretCountdown <= 0) {
          state.preview.secretRevealed = false;
          clearInterval(state.preview.secretTimer);
          renderPreview();
        } else {
          const el = document.getElementById('secretCountdownTxt');
          if (el) el.textContent = `Hides in ${state.preview.secretCountdown}s`;
        }
      }, 1000);
      renderPreview();
    });
    if (hideBtn) hideBtn.addEventListener('click', () => {
      state.preview.secretRevealed = false;
      clearInterval(state.preview.secretTimer);
      renderPreview();
    });
  }

  function openPreview(itemId) {
    clearInterval(state.preview.videoTimer);
    clearInterval(state.preview.secretTimer);
    if (state.preview.open && state.preview.itemId === itemId && !state.preview.editing) {
      closePreview();
      return;
    }
    state.preview = {
      open: true, itemId, editing: false, editIsNew: false, editTitle: '', editBody: '',
      zoom: 1, panX: 0, panY: 0, videoPlaying: false, videoStarted: false, videoState: 'idle', videoProgress: 0.28,
      videoMuted: false, videoTimer: null, secretRevealed: false, secretCountdown: 60, secretTimer: null,
    };
    renderPreview();
  }

  function openEditor(item, focusTitle) {
    state.preview.open = true;
    state.preview.editing = true;
    if (!item) {
      state.preview.editIsNew = true;
      state.preview.itemId = null;
      state.preview.editTitle = '';
      state.preview.editBody = '';
    } else {
      state.preview.editIsNew = false;
      state.preview.itemId = item.id;
      state.preview.editTitle = item.customTitle || '';
      state.preview.editBody = item.bodyText || item.linkUrl || '';
    }
    renderPreview();
    setTimeout(() => {
      const target = document.getElementById(focusTitle ? 'prevEditTitle' : 'prevEditBody') || document.getElementById('prevEditTitle');
      if (target) target.focus();
    }, 20);
  }

  function savePreviewEdit() {
    const titleEl = document.getElementById('prevEditTitle');
    const bodyEl = document.getElementById('prevEditBody');
    const title = titleEl ? titleEl.value.trim() : '';
    const body = bodyEl ? bodyEl.value : '';
    if (state.preview.editIsNew) {
      if (!body.trim()) return;
      state.items.unshift({
        id: 'c-' + Date.now(),
        kind: 'text',
        title: '',
        customTitle: title,
        bodyText: body,
        relativeTime: 'just now',
        sourceName: 'Clipboard',
        sourceGlyph: 'clipboard',
        favorite: false,
        categoryId: state.activeTabId !== 'history' && state.activeTabId !== 'favorites' && state.activeTabId !== 'quick-send' ? state.activeTabId : '',
        isQuickSend: false,
      });
      closePreview();
      showToast('Clip created', 'success');
      renderShelf();
    } else {
      const it = state.items.find((i) => i.id === state.preview.itemId);
      if (it) {
        it.customTitle = title;
        if (bodyEl && (it.kind === 'text' || it.kind === 'link')) {
          if (it.kind === 'text') it.bodyText = body;
          else it.linkUrl = body;
        }
      }
      state.preview.editing = false;
      showToast('Saved changes', 'success');
      renderShelf();
    }
  }

  function closePreview() {
    clearInterval(state.preview.videoTimer);
    clearInterval(state.preview.secretTimer);
    state.preview.open = false;
    state.preview.editing = false;
    renderPreview();
  }

  // ── Status Notch Simulator (status_notch.slint) ────────────────────────────
  function renderStatusNotch() {
    const sn = state.statusNotch;
    if (!sn.visible) {
      els.statusNotchHost.style.display = 'none';
      return;
    }
    els.statusNotchHost.style.display = 'block';
    els.statusNotchHost.className = `status-notch-host edge-${state.tokens.edge}`;
    const map = {
      received: { cls: 'ok', icon: I.check(), lead: 'Received from', device: 'Pixel 8' },
      sent: { cls: 'ok', icon: I.check(), lead: 'Sent to', device: 'Pixel 8' },
      queued: { cls: 'queued', icon: '•••', lead: 'Added to queue ·', device: 'Pixel 8' },
      error: { cls: 'error', icon: '!', lead: "Couldn't send to", device: 'Pixel 8' },
    };
    const cfg = map[sn.kind] || map.received;
    els.statusNotchHost.innerHTML = `
      <div class="status-notch-pill">
        <span class="sn-badge ${cfg.cls}">${cfg.icon}</span>
        <span class="sn-lead">${cfg.lead}</span>
        <span class="sn-device">${cfg.device}</span>
      </div>
    `;
  }

  // ── Bind Shelf Events ──────────────────────────────────────────────────────
  function bindShelfEvents(items) {
    const searchInput = document.getElementById('shelfSearchInput');
    if (searchInput) {
      searchInput.addEventListener('input', (e) => {
        const pos = e.target.selectionStart;
        state.searchQuery = e.target.value;
        renderShelf();
        const next = document.getElementById('shelfSearchInput');
        if (next) { next.focus(); next.setSelectionRange(pos, pos); }
      });
    }

    const searchClear = document.getElementById('searchClearBtn');
    if (searchClear) searchClear.addEventListener('click', () => { state.searchQuery = ''; renderShelf(); });

    const searchJump = document.getElementById('searchJumpBtn');
    if (searchJump) searchJump.addEventListener('click', () => {
      state.activeTabId = searchJump.dataset.cat;
      state.searchQuery = '';
      renderShelf();
    });

    const newClipBtn = document.getElementById('newClipBtn');
    if (newClipBtn) newClipBtn.addEventListener('click', () => openEditor(null, false));

    const aboutBtn = document.getElementById('aboutBtn');
    if (aboutBtn) aboutBtn.addEventListener('click', () => { state.showAbout = true; renderShelf(); });

    const copyMulti = document.getElementById('copyMultiBtn');
    if (copyMulti) copyMulti.addEventListener('click', () => {
      showToast(`Copied ${state.selectedIds.length} items`, 'success');
      state.selectedIds = [];
      renderShelf();
    });
    const clearMulti = document.getElementById('clearMultiBtn');
    if (clearMulti) clearMulti.addEventListener('click', () => { state.selectedIds = []; renderShelf(); });

    const dismissSend = document.getElementById('dismissSendBtn');
    if (dismissSend) dismissSend.addEventListener('click', () => { state.sendStatus.active = false; renderShelf(); });

    const hStackArm = document.getElementById('headerStackArmBtn');
    if (hStackArm) hStackArm.addEventListener('click', () => {
      state.stackArmed = true;
      state.tokens.mode = 'stack';
      renderShelf();
      renderLabBody();
    });
    const hStackClear = document.getElementById('headerStackClearBtn');
    if (hStackClear) hStackClear.addEventListener('click', () => {
      state.stackIds = [];
      state.stackArmed = false;
      renderShelf();
    });

    const stackPause = document.getElementById('stackPauseBtn');
    if (stackPause) stackPause.addEventListener('click', () => {
      state.stackArmed = false;
      state.tokens.mode = 'normal';
      renderShelf();
      renderLabBody();
    });
    const stackClear = document.getElementById('stackClearBtn');
    if (stackClear) stackClear.addEventListener('click', () => {
      state.stackIds = [];
      state.stackArmed = false;
      state.tokens.mode = 'normal';
      renderShelf();
      renderLabBody();
    });

    // Tab clicks & pill right-click & reorder
    els.notchBody.querySelectorAll('[data-tab]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.activeTabId = btn.dataset.tab;
        state.selectedIds = [];
        state.addingCategory = false;
        renderShelf({ resetScroll: true });
      });
    });

    els.notchBody.querySelectorAll('[data-cat-pill]').forEach((btn) => {
      const catId = btn.dataset.catPill;
      btn.addEventListener('contextmenu', (e) => {
        e.preventDefault();
        openPillMenu(catId, e.clientX, e.clientY);
      });
      btn.addEventListener('dragstart', () => {
        state.draggedPillId = catId;
        btn.classList.add('dragging-pill');
      });
      btn.addEventListener('dragover', (e) => {
        if (!state.draggedPillId || state.draggedPillId === catId) return;
        e.preventDefault();
        btn.classList.add('drop-hover');
      });
      btn.addEventListener('dragleave', () => btn.classList.remove('drop-hover'));
      btn.addEventListener('drop', (e) => {
        e.preventDefault();
        btn.classList.remove('drop-hover');
        if (state.draggedPillId && state.draggedPillId !== catId) {
          const from = state.categories.findIndex((c) => c.id === state.draggedPillId);
          const to = state.categories.findIndex((c) => c.id === catId);
          if (from >= 0 && to >= 0) {
            const [moved] = state.categories.splice(from, 1);
            state.categories.splice(to, 0, moved);
            renderShelf();
          }
        }
        state.draggedPillId = null;
      });
      btn.addEventListener('dragend', () => { state.draggedPillId = null; btn.classList.remove('dragging-pill'); });
    });

    const filterToggle = document.getElementById('filterToggleBtn');
    if (filterToggle) filterToggle.addEventListener('click', () => {
      state.filterMode = !state.filterMode;
      if (!state.filterMode) state.activeTypeFilter = 'all';
      renderShelf();
    });

    els.notchBody.querySelectorAll('[data-type-filter]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.activeTypeFilter = btn.dataset.typeFilter;
        renderShelf();
      });
    });

    // Add category flow (supports both inline & pinned slot)
    els.notchBody.querySelectorAll('#addCatBtn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.addingCategory = true;
        state.newCategoryName = '';
        renderShelf();
        const inp = els.notchBody.querySelector('#newCatInput');
        if (inp) inp.focus();
      });
    });

    const submitNewCat = () => {
      const inp = els.notchBody.querySelector('#newCatInput');
      const name = (inp ? inp.value : state.newCategoryName).trim();
      if (name) {
        const id = 'cat-' + Date.now();
        state.categories.push({ id, name, colorHex: '', privateCat: false });
        state.activeTabId = id;
        showToast(`Created "${name}"`, 'success');
      }
      state.addingCategory = false;
      state.newCategoryName = '';
      renderShelf();
    };
    els.notchBody.querySelectorAll('#newCatInput').forEach((inp) => {
      inp.addEventListener('input', (e) => { state.newCategoryName = e.target.value; });
      inp.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') submitNewCat();
        if (e.key === 'Escape') { state.addingCategory = false; renderShelf(); }
      });
    });
    els.notchBody.querySelectorAll('#confirmCatBtn').forEach((b) => b.addEventListener('click', submitNewCat));
    els.notchBody.querySelectorAll('#cancelCatBtn').forEach((b) => b.addEventListener('click', () => { state.addingCategory = false; renderShelf(); }));

    // Tab track wheel scroll -> horizontal
    const tabTrack = document.getElementById('tabScrollTrack');
    if (tabTrack) {
      tabTrack.addEventListener('wheel', (e) => {
        if (tabTrack.scrollWidth > tabTrack.clientWidth) {
          e.preventDefault();
          const d = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
          tabTrack.scrollLeft += d * (isVertical() ? 0.5 : 1);
          updateScrollFades();
        }
      }, { passive: false });
      tabTrack.addEventListener('scroll', updateScrollFades);
    }

    // Cards wheel scroll -> horizontal on top/bottom
    const scroller = document.getElementById('cardsScroller');
    if (scroller) {
      scroller.addEventListener('wheel', (e) => {
        if (!isVertical()) {
          e.preventDefault();
          const d = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
          scroller.scrollLeft += d * 1.1;
        }
        updateScrollFades();
      }, { passive: false });
      scroller.addEventListener('scroll', updateScrollFades);
    }

    // Card interactions
    els.notchBody.querySelectorAll('.shelf-card').forEach((cardEl) => {
      const id = cardEl.dataset.cardId;
      const idx = Number(cardEl.dataset.cardIdx);

      cardEl.addEventListener('click', (e) => {
        if (e.target.closest('.card-action-btn')) return;
        state.keyboardNav = false;
        state.focusedIndex = idx;
        if (e.ctrlKey || e.metaKey) {
          const pos = state.selectedIds.indexOf(id);
          if (pos >= 0) state.selectedIds.splice(pos, 1);
          else state.selectedIds.push(id);
        } else if (e.shiftKey && state.selectedIds.length > 0) {
          const anchorIdx = items.findIndex((it) => it.id === state.selectedIds[0]);
          if (anchorIdx >= 0) {
            const lo = Math.min(anchorIdx, idx), hi = Math.max(anchorIdx, idx);
            state.selectedIds = items.slice(lo, hi + 1).map((it) => it.id);
          }
        } else {
          state.selectedIds = [id];
        }
        renderShelf();
      });

      cardEl.addEventListener('dblclick', (e) => {
        if (e.target.closest('.card-action-btn')) return;
        copyCard(id);
      });

      cardEl.addEventListener('contextmenu', (e) => {
        e.preventDefault();
        openCardMenu(id, e.clientX, e.clientY);
      });

      cardEl.addEventListener('dragstart', () => {
        state.draggedCardId = id;
        setTimeout(() => {
          const zone = document.getElementById('cardSendZone');
          if (!zone) renderShelf();
        }, 10);
      });
      cardEl.addEventListener('dragend', () => {
        if (state.draggedCardId) {
          state.draggedCardId = null;
          renderShelf();
        }
      });
    });

    // Hover action buttons
    els.notchBody.querySelectorAll('.card-action-btn').forEach((btn) => {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        const act = btn.dataset.action;
        const id = btn.dataset.id;
        if (act === 'delete') deleteCard(id);
        else if (act === 'fav') toggleFav(id);
        else if (act === 'preview') openPreview(id);
        else if (act === 'save') saveQuickSendCard(id);
      });
    });

    // Drag-mode / Quick Send box interactions
    els.notchBody.querySelectorAll('[data-device-id]').forEach((btn) => {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        const did = btn.dataset.deviceId;
        const dev = state.devices.find((d) => d.id === did);
        if (!dev || !dev.sendable) return;
        state.devices.forEach((d) => { d.selected = d.id === did; });
        renderShelf();
      });
    });
    const qsBox = document.getElementById('quickSendBox');
    if (qsBox) {
      qsBox.addEventListener('click', () => {
        const dev = state.devices.find((d) => d.selected) || state.devices[0];
        showToast(`Sent to ${dev.alias}`, 'success');
      });
      qsBox.addEventListener('dragover', (e) => { e.preventDefault(); qsBox.classList.add('hot'); });
      qsBox.addEventListener('dragleave', () => qsBox.classList.remove('hot'));
      qsBox.addEventListener('drop', (e) => {
        e.preventDefault();
        qsBox.classList.remove('hot');
        const dev = state.devices.find((d) => d.selected) || state.devices[0];
        state.draggedCardId = null;
        showToast(`Sent card to ${dev.alias}`, 'success');
        renderShelf();
      });
    }
    const dz = document.getElementById('dropZoneBox');
    if (dz) dz.addEventListener('click', () => showToast('Dropped item saved to All', 'success'));
  }

  function bindAboutEvents() {
    const closeBtn = document.getElementById('closeAboutBtn');
    if (closeBtn) closeBtn.addEventListener('click', () => { state.showAbout = false; renderShelf(); });
  }

  function updateScrollFades() {
    const scroller = document.getElementById('cardsScroller');
    const fadeStart = document.getElementById('cardsFadeStart');
    const fadeEnd = document.getElementById('cardsFadeEnd');
    if (scroller && fadeStart && fadeEnd) {
      if (isVertical()) {
        fadeStart.classList.toggle('visible', scroller.scrollTop > 2);
        fadeEnd.classList.toggle('visible', scroller.scrollTop < scroller.scrollHeight - scroller.clientHeight - 2);
      } else {
        fadeStart.classList.toggle('visible', scroller.scrollLeft > 2);
        fadeEnd.classList.toggle('visible', scroller.scrollLeft < scroller.scrollWidth - scroller.clientWidth - 2);
      }
    }

    const tabTrack = document.getElementById('tabScrollTrack');
    const tabFadeL = document.getElementById('tabFadeLeft');
    const tabFadeR = document.getElementById('tabFadeRight');
    const pinnedAdd = document.getElementById('pinnedAddSlot');
    const inlineAdd = document.getElementById('inlineAddSlot');
    if (tabTrack) {
      const overflows = tabTrack.scrollWidth > tabTrack.clientWidth + 2;
      if (pinnedAdd && inlineAdd && !isVertical() && !state.filterMode) {
        pinnedAdd.style.display = overflows || state.addingCategory ? 'flex' : 'none';
        inlineAdd.style.visibility = overflows || state.addingCategory ? 'hidden' : 'visible';
      }
      if (tabFadeL) tabFadeL.classList.toggle('visible', tabTrack.scrollLeft > 2);
      if (tabFadeR) tabFadeR.classList.toggle('visible', (isVertical() || state.filterMode) && tabTrack.scrollLeft < tabTrack.scrollWidth - tabTrack.clientWidth - 2);
    }
  }

  // ── Card Actions ───────────────────────────────────────────────────────────
  function copyCard(id) {
    state.copiedCardId = id;
    clearTimeout(state.copiedTimer);
    renderShelf();
    state.copiedTimer = setTimeout(() => {
      state.copiedCardId = '';
      renderShelf();
    }, 1100);
  }

  function toggleFav(id) {
    const it = state.items.find((i) => i.id === id);
    if (!it) return;
    it.favorite = !it.favorite;
    renderShelf();
  }

  function saveQuickSendCard(id) {
    const it = state.items.find((i) => i.id === id);
    if (!it || it.saveState) return;
    it.saveState = 'saved';
    it.hasLibraryCopy = true;
    showToast('Saved to device', 'success');
    renderShelf();
  }

  function deleteCard(id) {
    const idx = state.items.findIndex((i) => i.id === id);
    if (idx < 0) return;
    const [removed] = state.items.splice(idx, 1);
    state.selectedIds = state.selectedIds.filter((s) => s !== id);
    state.stackIds = state.stackIds.filter((s) => s !== id);
    if (state.preview.itemId === id) closePreview();
    renderShelf();
    showToast('Deleted item', 'deleted', 'Undo', () => {
      state.items.splice(idx, 0, removed);
      renderShelf();
    });
  }

  // ── Context Menus (Card Menu & Category Pill Menu) ─────────────────────────
  function openCardMenu(id, x, y) {
    state.ctxMenu = { type: 'card', id, x, y, page: 'main' };
    renderCtxMenu();
  }

  function openPillMenu(catId, x, y) {
    state.ctxMenu = { type: 'pill', id: catId, x, y, page: 'main', colorExpanded: false };
    renderCtxMenu();
  }

  function closeCtxMenu() {
    state.ctxMenu = null;
    els.ctxBackdrop.style.display = 'none';
    els.ctxMenu.style.display = 'none';
  }

  function renderCtxMenu() {
    const m = state.ctxMenu;
    if (!m) return closeCtxMenu();

    els.ctxBackdrop.style.display = 'block';
    els.ctxMenu.style.display = 'flex';
    els.ctxMenu.className = `ctx-menu${m.type === 'pill' ? ' pill-menu' : ''}`;

    if (m.type === 'pill') {
      const cat = state.categories.find((c) => c.id === m.id);
      if (!cat) return closeCtxMenu();
      const sName = D.swatchName(cat.colorHex);
      if (m.page === 'confirm-delete') {
        els.ctxMenu.innerHTML = `
          <div style="padding:5px 8px;">
            <div style="font-size:11.5px;font-weight:600;color:var(--ink);">Delete "${esc(cat.name)}"?</div>
            <div style="font-size:10.5px;color:var(--ink-2);margin-top:3px;">Items stay in All, uncategorized.</div>
          </div>
          <div class="menu-sep"></div>
          <button class="menu-row" data-pm="cancel"><span class="m-icon"></span><span class="m-text">Cancel</span></button>
          <button class="menu-row danger" data-pm="confirm-del"><span class="m-icon">${I.trash()}</span><span class="m-text">Delete category</span></button>
        `;
      } else {
        els.ctxMenu.innerHTML = `
          <button class="menu-row" data-pm="toggle-color">
            <span class="m-icon">${I.palette()}</span>
            <span class="m-text">Colour</span>
            <span class="pill-color-chip${m.colorExpanded ? ' expanded' : ''}">
              ${cat.colorHex ? `<span class="pill-color-dot" style="background:${cat.colorHex};"></span>` : I.slash({ w: 10, h: 10 })}
              <span>${esc(sName)}</span>
            </span>
          </button>
          ${m.colorExpanded ? `
            <div class="swatch-drawer">
              <div class="swatch-row">
                ${D.CATEGORY_COLORS_MUTED.map((sw) => `
                  <button class="swatch-circle${cat.colorHex.toUpperCase() === sw.hex ? ' selected' : ''}" style="background:${sw.hex};" data-pm-color="${sw.hex}" title="${sw.name}">
                    ${cat.colorHex.toUpperCase() === sw.hex ? I.check() : ''}
                  </button>
                `).join('')}
              </div>
              <div class="swatch-row">
                ${D.CATEGORY_COLORS_TONAL.map((sw) => `
                  <button class="swatch-circle${cat.colorHex.toUpperCase() === sw.hex ? ' selected' : ''}" style="background:${sw.hex};" data-pm-color="${sw.hex}" title="${sw.name}">
                    ${cat.colorHex.toUpperCase() === sw.hex ? I.check() : ''}
                  </button>
                `).join('')}
              </div>
              <div style="display:flex;">
                <button class="pill-color-chip${!cat.colorHex ? ' expanded' : ''}" style="cursor:pointer;background:transparent;" data-pm-color="">
                  ${I.slash({ w: 10, h: 10 })}<span>None</span>
                </button>
              </div>
            </div>
          ` : ''}
          <div class="menu-sep"></div>
          <button class="menu-row" data-pm="private">
            <span class="m-icon">${I.lock()}</span>
            <span class="m-text">Private</span>
            ${cat.privateCat ? `<span class="m-detail">PC only</span><span class="m-check">${I.check()}</span>` : ''}
          </button>
          <button class="menu-row" data-pm="shortcut">
            <span class="m-icon" style="border:1.2px solid currentColor;border-radius:2.5px;width:13px;height:11px;"></span>
            <span class="m-text">Shortcut…</span>
          </button>
          <div class="menu-sep"></div>
          <button class="menu-row danger" data-pm="ask-del">
            <span class="m-icon">${I.trash()}</span>
            <span class="m-text">Delete category</span>
          </button>
        `;
      }
      bindPillMenuEvents(cat);
    } else {
      const card = state.items.find((i) => i.id === m.id);
      if (!card) return closeCtxMenu();
      const inStack = state.stackIds.includes(card.id);
      const selN = state.selectedIds.includes(card.id) && state.selectedIds.length > 1 ? state.selectedIds.length : 0;

      if (m.page === 'transforms') {
        const rows = card.kind === 'color'
          ? [['color_hex', 'Copy as HEX'], ['color_rgb', 'Copy as RGB'], ['color_hsl', 'Copy as HSL']]
          : card.kind === 'link'
            ? [['strip_tracking', 'Strip tracking parameters']]
            : [['upper', 'UPPERCASE'], ['lower', 'lowercase'], ['title', 'Title Case'], ['trim', 'Trim & clean whitespace'], ['join', 'Join lines']];
        els.ctxMenu.innerHTML = `
          <button class="menu-row" data-cm="back"><span class="m-icon">${I.chevronLeft()}</span><span class="m-text">Transform &amp; copy</span></button>
          <div class="menu-sep"></div>
          ${rows.map(([k, lbl]) => `<button class="menu-row" data-cm-tr="${k}"><span class="m-icon"></span><span class="m-text">${lbl}</span></button>`).join('')}
        `;
      } else if (m.page === 'categories') {
        els.ctxMenu.innerHTML = `
          <button class="menu-row" data-cm="back"><span class="m-icon">${I.chevronLeft()}</span><span class="m-text">Move to category</span></button>
          <div class="menu-sep"></div>
          <button class="menu-row" data-cm-cat="">
            <span class="m-icon"></span><span class="m-text">None (All)</span>
            ${!card.categoryId ? `<span class="m-check">${I.check()}</span>` : ''}
          </button>
          ${state.categories.map((c) => `
            <button class="menu-row" data-cm-cat="${esc(c.id)}">
              <span class="m-icon"></span><span class="m-text">${esc(c.name)}</span>
              <span class="m-detail">${countForTab(c.id)}</span>
              ${card.categoryId === c.id ? `<span class="m-check">${I.check()}</span>` : ''}
            </button>
          `).join('')}
        `;
      } else {
        // Exact row-for-row match to crates/cloudwind-shelf-ui/ui/app.slint lines 3370-3543
        const dev = state.devices.find((d) => d.selected && d.sendable);
        const isFileBacked = card.kind === 'image' || card.kind === 'video' || card.kind === 'file';
        const canOpen = (!card.secretConcealed && card.kind !== 'text' && card.kind !== 'color') || !!card.protectedFile;
        const canReveal = !card.secretConcealed && isFileBacked;
        const canCopyPlain = !card.secretConcealed && (card.kind === 'text' || card.kind === 'link');
        const canTransform = !card.secretConcealed && (card.kind === 'text' || card.kind === 'link' || card.kind === 'color');

        els.ctxMenu.innerHTML = `
          ${card.secretConcealed ? `
            <button class="menu-row" data-cm="copy"><span class="m-icon">${I.copy()}</span><span class="m-text">Copy secret</span></button>
            <button class="menu-row" data-cm="edit"><span class="m-icon">${I.edit()}</span><span class="m-text">Rename title</span></button>
            <button class="menu-row" data-cm="secret-keep">
              <span class="m-icon" style="color:${card.secretKept ? 'var(--accent)' : 'var(--ink-2)'};">${I.save()}</span>
              <span class="m-text">Keep</span>
              ${card.secretKept ? `<span class="m-check">${I.check()}</span>` : `<span class="m-detail">Don't expire</span>`}
            </button>
          ` : `
            <button class="menu-row" data-cm="copy"><span class="m-icon">${I.copy()}</span><span class="m-text">${selN ? `Copy ${selN} items` : 'Copy'}</span></button>
          `}

          ${canOpen ? `<button class="menu-row" data-cm="open"><span class="m-icon">${I.open()}</span><span class="m-text">Open</span></button>` : ''}
          ${canReveal ? `<button class="menu-row" data-cm="reveal"><span class="m-icon">${I.folder()}</span><span class="m-text">Show in folder</span></button>` : ''}
          ${canCopyPlain ? `<button class="menu-row" data-cm="copy-plain"><span class="m-icon">${I.copy()}</span><span class="m-text">Copy as plain text</span><span class="m-detail">Shift+Enter</span></button>` : ''}
          ${canTransform ? `<button class="menu-row" data-cm="page-transforms"><span class="m-icon">${I.transform()}</span><span class="m-text">Transform &amp; copy</span><span class="m-right-icon">${I.chevronRight()}</span></button>` : ''}

          ${!card.secretConcealed ? `
            <button class="menu-row" data-cm="send"><span class="m-icon" style="color:var(--accent);">${I.send()}</span><span class="m-text">${selN ? `Send ${selN} items` : 'Send to device'}</span><span class="m-detail">${esc(dev ? dev.alias : 'Offline')}</span></button>
          ` : ''}

          ${card.canSave && !card.secretConcealed ? `
            <button class="menu-row" data-cm="save-device">
              <span class="m-icon">${card.saveState === 'saved' ? I.check() : I.save()}</span>
              <span class="m-text">${card.saveState === 'saved' ? 'Saved to device' : 'Save to device'}</span>
            </button>
          ` : ''}

          ${!card.secretConcealed ? `
            <button class="menu-row" data-cm="edit"><span class="m-icon">${I.edit()}</span><span class="m-text">${card.kind === 'text' || card.kind === 'link' ? 'Edit clip' : 'Rename'}</span><span class="m-detail">${card.kind === 'text' || card.kind === 'link' ? 'Ctrl+E' : 'Ctrl+R'}</span></button>
          ` : ''}

          <button class="menu-row" data-cm="stack-create"><span class="m-icon" style="color:var(--orange);">${I.stack()}</span><span class="m-text">Create stack</span><span class="m-detail">Alt+S</span></button>
          <button class="menu-row" data-cm="stack-toggle"><span class="m-icon" style="color:var(--orange);">${I.stack()}</span><span class="m-text">${selN ? `Add ${selN} to paste stack` : (inStack ? 'Remove from paste stack' : 'Add to paste stack')}</span></button>
          <button class="menu-row" data-cm="page-categories"><span class="m-icon">${I.folder()}</span><span class="m-text">${selN ? `Move ${selN} to category` : (!card.ttlText ? 'Move to category' : 'Save to category')}</span><span class="m-right-icon">${I.chevronRight()}</span></button>
          <button class="menu-row" data-cm="protect"><span class="m-icon" style="color:var(--orange);">${I.lock()}</span><span class="m-text">${card.secretConcealed ? 'Unprotect' : selN ? `Protect ${selN} items` : 'Protect'}</span><span class="m-detail">${card.secretConcealed ? '' : 'Encrypt'}</span></button>
          <div class="menu-sep"></div>
          <button class="menu-row danger" data-cm="delete"><span class="m-icon">${I.trash()}</span><span class="m-text">${selN ? `Delete ${selN} items` : (card.secretConcealed ? 'Delete secret' : 'Delete')}</span></button>
        `;
      }
      bindCardMenuEvents(card);
    }

    // Clamp menu inside viewport
    const mw = els.ctxMenu.offsetWidth || 212;
    const mh = els.ctxMenu.offsetHeight || 220;
    const left = clamp(m.x, 8, window.innerWidth - mw - 8);
    const top = clamp(m.y, 8, window.innerHeight - mh - 8);
    els.ctxMenu.style.left = `${left}px`;
    els.ctxMenu.style.top = `${top}px`;
  }

  function bindPillMenuEvents(cat) {
    els.ctxMenu.querySelectorAll('[data-pm]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const a = btn.dataset.pm;
        if (a === 'toggle-color') { state.ctxMenu.colorExpanded = !state.ctxMenu.colorExpanded; renderCtxMenu(); }
        else if (a === 'private') { cat.privateCat = !cat.privateCat; closeCtxMenu(); renderShelf(); }
        else if (a === 'shortcut') { closeCtxMenu(); showToast(`Assign shortcut for ${cat.name}`, 'info'); }
        else if (a === 'ask-del') { state.ctxMenu.page = 'confirm-delete'; renderCtxMenu(); }
        else if (a === 'cancel') closeCtxMenu();
        else if (a === 'confirm-del') {
          state.categories = state.categories.filter((c) => c.id !== cat.id);
          if (state.activeTabId === cat.id) state.activeTabId = 'history';
          closeCtxMenu();
          showToast(`Deleted "${cat.name}"`, 'deleted');
          renderShelf();
        }
      });
    });
    els.ctxMenu.querySelectorAll('[data-pm-color]').forEach((btn) => {
      btn.addEventListener('click', () => {
        cat.colorHex = btn.dataset.pmColor;
        state.ctxMenu.colorExpanded = false;
        renderShelf();
        renderCtxMenu();
      });
    });
  }

  function bindCardMenuEvents(card) {
    els.ctxMenu.querySelectorAll('[data-cm]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const a = btn.dataset.cm;
        if (a === 'back') { state.ctxMenu.page = 'main'; renderCtxMenu(); }
        else if (a === 'page-transforms') { state.ctxMenu.page = 'transforms'; renderCtxMenu(); }
        else if (a === 'page-categories') { state.ctxMenu.page = 'categories'; renderCtxMenu(); }
        else if (a === 'copy') { closeCtxMenu(); copyCard(card.id); }
        else if (a === 'open') { closeCtxMenu(); showToast(`Opened ${card.customTitle || card.title || card.kind}`, 'info'); }
        else if (a === 'reveal') { closeCtxMenu(); showToast(`Revealed ${card.title} in Explorer`, 'info'); }
        else if (a === 'save-device') { closeCtxMenu(); saveQuickSendCard(card.id); }
        else if (a === 'secret-keep') {
          card.secretKept = !card.secretKept;
          card.ttlText = card.secretKept ? '' : 'Expires in 58m';
          closeCtxMenu();
          showToast(card.secretKept ? 'Secret kept permanently' : 'Secret auto-expiry restored', 'success');
          renderShelf();
        }
        else if (a === 'copy-plain') { closeCtxMenu(); showToast('Copied as plain text', 'success'); }
        else if (a === 'send') { closeCtxMenu(); showToast('Sent to Pixel 8', 'success'); }
        else if (a === 'edit') { closeCtxMenu(); openEditor(card, false); }
        else if (a === 'stack-create') {
          if (!state.stackIds.includes(card.id)) state.stackIds.push(card.id);
          state.stackArmed = true;
          state.tokens.mode = 'stack';
          closeCtxMenu();
          renderShelf();
          renderLabBody();
        } else if (a === 'stack-toggle') {
          const idx = state.stackIds.indexOf(card.id);
          if (idx >= 0) state.stackIds.splice(idx, 1);
          else state.stackIds.push(card.id);
          closeCtxMenu();
          renderShelf();
        } else if (a === 'protect') {
          card.secretConcealed = !card.secretConcealed;
          if (card.secretConcealed && !card.secretLabel) card.secretLabel = 'Secret';
          closeCtxMenu();
          showToast(card.secretConcealed ? 'Protected & encrypted' : 'Unprotected item', 'success');
          renderShelf();
        } else if (a === 'delete') {
          closeCtxMenu();
          deleteCard(card.id);
        }
      });
    });
    els.ctxMenu.querySelectorAll('[data-cm-tr]').forEach((btn) => {
      btn.addEventListener('click', () => {
        closeCtxMenu();
        showToast('Transformed & copied', 'success');
      });
    });
    els.ctxMenu.querySelectorAll('[data-cm-cat]').forEach((btn) => {
      btn.addEventListener('click', () => {
        card.categoryId = btn.dataset.cmCat;
        closeCtxMenu();
        const cat = state.categories.find((c) => c.id === card.categoryId);
        showToast(cat ? `Moved to ${cat.name}` : 'Removed from category', 'success');
        renderShelf();
      });
    });
  }

  // ── Visual Lab Inspector Panel ─────────────────────────────────────────────
  function setToken(key, val) {
    state.tokens[key] = val;
    saveTokens();
    applyTokens();
    // Re-render shelf when layout/text/card structure flags change
    if (['edge', 'floating', 'shelfTier', 'cardSizePreset', 'theme', 'mode',
         'colorShowRgb', 'showTextTypeLabel', 'showPickHints', 'forceHoverCard',
         'showCardSendZone', 'fileGlyphSize', 'fileGlowAlpha'].includes(key)) {
      renderShelf();
    }
  }

  function applyCardSizePreset(sizeIdx) {
    const p = D.CARD_SIZE_PRESETS[sizeIdx];
    if (!p) return;
    Object.assign(state.tokens, {
      cardSizePreset: sizeIdx,
      cardWidth: p.width,
      cardHeight: p.height,
      cardGap: p.gap,
      cardRadius: p.radius,
      cardPad: p.pad,
      bodySize: p.bodySize,
      bodyLine: p.bodyLine,
      labelSize: p.labelSize,
      footerH: p.footerH,
      contentFooterGap: p.contentGap,
      sourceIconSize: p.icon,
      metaSize: p.metaSize,
      hintSize: p.hintSize,
      fileGlyphSize: p.glyph,
      actionBtnSize: p.button,
      actionIconSize: p.buttonIcon,
      playBadgeSize: p.playBadge,
    });
    saveTokens();
    renderShelf();
    renderLabBody();
  }

  function applyThemePreset(themeName) {
    const pal = D.THEME_PALETTES[themeName];
    if (!pal) return;
    state.tokens.theme = themeName;
    Object.assign(state.tokens, pal);
    if (state.tokens.floating) {
      state.tokens.panelShadowBlur = 9;
    }
    saveTokens();
    renderShelf();
    renderLabBody();
  }

  function applyNamedPreset(preset) {
    if (preset === 'slint') {
      state.tokens = Object.assign({}, D.SLINT_DEFAULTS);
    } else if (preset === 'glass') {
      Object.assign(state.tokens, D.SLINT_DEFAULTS, {
        floating: true,
        edgeGap: 14,
        panelBg: '#0c0e14',
        panelBgAlpha: 72,
        panelBlur: 28,
        panelRadius: 20,
        panelBorderColor: '#ffffff',
        panelBorderAlpha: 18,
        panelShadowBlur: 22,
        panelShadowAlpha: 45,
        cardBg: '#ffffff',
        cardBgAlpha: 9,
        cardHoverBg: '#ffffff',
        cardHoverBgAlpha: 14,
        cardBorderAlpha: 12,
      });
    } else if (preset === 'compact') {
      Object.assign(state.tokens, D.SLINT_DEFAULTS);
      applyCardSizePreset(0);
      Object.assign(state.tokens, { panelPad: 10, tabHeight: 24, tabRadius: 12, tabFontSize: 10.5, searchHeight: 22 });
    } else if (preset === 'airy') {
      Object.assign(state.tokens, D.SLINT_DEFAULTS, {
        floating: true,
        edgeGap: 18,
        cardWidth: 212,
        cardHeight: 148,
        cardGap: 14,
        cardRadius: 18,
        cardPad: 14,
        bodySize: 13,
        bodyLine: 18.5,
        panelPad: 16,
        panelRadius: 24,
        panelShadowBlur: 24,
      });
    }
    saveTokens();
    renderShelf();
    renderLabBody();
  }

  function renderLabBody() {
    const t = state.tokens;
    const tab = state.labTab;
    let html = '';

    const seg = (key, label, options) => `
      <div class="lab-row">
        <label>${label}</label>
        <div class="seg-group">
          ${options.map(([v, lbl]) => `<button class="seg-btn${String(t[key]) === String(v) ? ' active' : ''}" data-seg="${key}" data-val="${v}">${lbl}</button>`).join('')}
        </div>
      </div>
    `;

    const range = (key, label, min, max, step, unit) => `
      <div class="lab-row">
        <label>${label}</label>
        <div class="lab-control">
          <input type="range" min="${min}" max="${max}" step="${step}" value="${t[key]}" data-range="${key}" data-unit="${unit || ''}" />
          <span class="lab-val" id="val-${key}">${t[key]}${unit || ''}</span>
        </div>
      </div>
    `;

    const color = (key, label) => `
      <div class="lab-row">
        <label>${label}</label>
        <div class="lab-control">
          <input type="color" value="${t[key]}" data-color="${key}" />
          <span class="lab-val" id="val-${key}">${t[key]}</span>
        </div>
      </div>
    `;

    const toggle = (key, label) => `
      <div class="lab-row">
        <label>${label}</label>
        <button class="lab-switch${t[key] ? ' on' : ''}" data-toggle="${key}" aria-pressed="${!!t[key]}"></button>
      </div>
    `;

    const select = (key, label, options) => `
      <div class="lab-row">
        <label>${label}</label>
        <div class="lab-control">
          <select data-select="${key}">
            ${options.map(([v, lbl]) => `<option value="${esc(v)}"${t[key] === v ? ' selected' : ''}>${esc(lbl)}</option>`).join('')}
          </select>
        </div>
      </div>
    `;

    if (tab === 'layout') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Quick Starting Presets</div>
          <div class="lab-preset-grid">
            <button class="lab-preset-btn" data-preset="slint">Slint 1:1 Default</button>
            <button class="lab-preset-btn" data-preset="glass">Frosted Glass</button>
            <button class="lab-preset-btn" data-preset="compact">Compact Dense</button>
            <button class="lab-preset-btn" data-preset="airy">Editorial Airy</button>
          </div>
        </div>

        <div class="lab-section">
          <div class="lab-section-title">Dock Edge &amp; Shell Style</div>
          ${seg('edge', 'Mount Edge', [['top', 'Top'], ['bottom', 'Bottom'], ['left', 'Left'], ['right', 'Right']])}
          ${seg('floating', 'Mount Style', [['false', 'Docked'], ['true', 'Floating']])}
          ${t.floating ? range('edgeGap', 'Floating Edge Gap', 4, 48, 1, 'px') : ''}
          ${seg('theme', 'Theme', [['dark', 'Dark'], ['light', 'Light']])}
          ${seg('mode', 'Shelf Mode', [['normal', 'Normal'], ['drag', 'Drag'], ['stack', 'Stack']])}
        </div>

        <div class="lab-section">
          <div class="lab-section-title">Slint Size Tiers</div>
          ${seg('shelfTier', 'Shelf Size Tier', [['0', 'XS'], ['1', 'S'], ['2', 'M'], ['3', 'L'], ['4', 'XL']])}
          ${seg('cardSizePreset', 'Card Size Preset', [['0', 'S'], ['1', 'M'], ['2', 'Def'], ['3', 'L']])}
          ${range('animDuration', 'Open/Close Anim', 0, 500, 10, 'ms')}
        </div>

        <div class="lab-section">
          <div class="lab-section-title">Desktop Environment &amp; State Simulators</div>
          ${toggle('showTaskbar', 'Bottom Taskbar')}
          ${toggle('showWallpaper', 'Wallpaper Image')}
          ${range('wallpaperDim', 'Wallpaper Dim', 0, 75, 1, '%')}
          ${range('wallpaperBlur', 'Wallpaper Blur', 0, 24, 1, 'px')}
          ${toggle('showPickHints', 'Always Show Ctrl+1..9')}
          ${toggle('forceHoverCard', 'Force Hover on Card #2')}
          ${toggle('showCardSendZone', 'Show Drag Quick Send')}
          <div class="lab-row">
            <label>Simulate Overlay</label>
            <div class="seg-group">
              <button class="seg-btn" data-sim="toast">Toast</button>
              <button class="seg-btn" data-sim="send-pill">Send Pill</button>
              <button class="seg-btn" data-sim="notch">Notch</button>
            </div>
          </div>
        </div>
      `;
    } else if (tab === 'surface') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Shelf Panel Background &amp; Glass</div>
          ${color('panelBg', 'Background Color')}
          ${range('panelBgAlpha', 'Background Opacity', 10, 100, 1, '%')}
          ${range('panelBlur', 'Backdrop Blur', 0, 48, 1, 'px')}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Panel Shape, Border &amp; Shadow</div>
          ${range('panelRadius', 'Corner Radius', 0, 36, 1, 'px')}
          ${range('panelFlare', 'Concave Flare Size', 0, 28, 1, 'px')}
          ${range('panelPad', 'Inner Padding', 4, 28, 1, 'px')}
          ${color('panelBorderColor', 'Border Color')}
          ${range('panelBorderAlpha', 'Border Opacity', 0, 60, 1, '%')}
          ${range('panelBorderWidth', 'Border Width', 0, 3, 0.5, 'px')}
          ${range('panelShadowBlur', 'Drop Shadow Blur', 0, 48, 1, 'px')}
          ${range('panelShadowAlpha', 'Drop Shadow Opacity', 0, 85, 1, '%')}
        </div>
      `;
    } else if (tab === 'cards') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Card Dimensions &amp; Spacing</div>
          ${range('cardWidth', 'Card Width', 120, 320, 2, 'px')}
          ${range('cardHeight', 'Card Height', 84, 240, 2, 'px')}
          ${range('cardGap', 'Card Gap', 4, 28, 1, 'px')}
          ${range('cardPad', 'Card Padding', 6, 24, 1, 'px')}
          ${range('cardRadius', 'Card Radius', 0, 28, 1, 'px')}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Card Surface, Borders &amp; Focus</div>
          ${color('cardBg', 'Card Background')}
          ${range('cardBgAlpha', 'Card Bg Opacity', 0, 100, 1, '%')}
          ${color('cardHoverBg', 'Card Hover Bg')}
          ${range('cardHoverBgAlpha', 'Hover Bg Opacity', 0, 100, 1, '%')}
          ${color('cardBorderColor', 'Border Color')}
          ${range('cardBorderAlpha', 'Border Opacity', 0, 50, 1, '%')}
          ${range('cardHoverBorderAlpha', 'Hover Border Opacity', 0, 60, 1, '%')}
          ${range('cardBorderWidth', 'Border Width', 0, 3, 0.5, 'px')}
          ${range('cardShadowBlur', 'Card Shadow Blur', 0, 24, 1, 'px')}
          ${range('cardShadowAlpha', 'Card Shadow Opacity', 0, 60, 1, '%')}
          ${color('cardFocusColor', 'Selection Ring Color')}
          ${range('cardFocusWidth', 'Selection Ring Width', 1, 4, 0.5, 'px')}
        </div>
      `;
    } else if (tab === 'type') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Font Families</div>
          ${select('fontSans', 'UI / Body Font', [
            ['"Segoe UI", system-ui, -apple-system, sans-serif', 'Segoe UI (Slint Default)'],
            ['"Segoe UI Variable Text", "Segoe UI", sans-serif', 'Segoe UI Variable'],
            ['system-ui, -apple-system, BlinkMacSystemFont, sans-serif', 'System UI / SF Pro'],
            ['"Inter", system-ui, sans-serif', 'Inter'],
            ['"Roboto", system-ui, sans-serif', 'Roboto'],
            ['"Arial", sans-serif', 'Arial'],
            ['"Georgia", serif', 'Georgia Serif'],
          ])}
          ${select('fontMono', 'Monospace Font', [
            ['"Consolas", "Cascadia Mono", ui-monospace, monospace', 'Consolas (Slint Default)'],
            ['"Cascadia Code", "Consolas", monospace', 'Cascadia Code'],
            ['"JetBrains Mono", ui-monospace, monospace', 'JetBrains Mono'],
            ['ui-monospace, SFMono-Regular, monospace', 'System Monospace'],
          ])}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Body Text &amp; Transparency</div>
          ${range('bodySize', 'Body Font Size', 9, 20, 0.5, 'px')}
          ${range('bodyLine', 'Body Line Height', 11, 28, 0.5, 'px')}
          ${range('bodyWeight', 'Body Font Weight', 300, 700, 50, '')}
          ${range('titleWeight', 'Title Font Weight', 400, 800, 50, '')}
          ${color('bodyColor', 'Body Text Color')}
          ${range('bodyOpacity', 'Body Transparency', 20, 100, 1, '%')}
          ${range('letterSpacing', 'Letter Spacing', -0.5, 1.5, 0.1, 'px')}
          ${range('textMaxLines', 'Text Card Max Lines', 1, 6, 1, '')}
          ${range('titleMaxLines', 'Link/File Max Lines', 1, 4, 1, '')}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Labels, Domain &amp; Footer Meta</div>
          ${range('labelSize', 'Small Label Size', 8, 15, 0.5, 'px')}
          ${range('metaSize', 'Footer Meta Size', 8, 15, 0.5, 'px')}
          ${color('metaColor', 'Meta Text Color')}
          ${range('metaOpacity', 'Meta Opacity', 15, 100, 1, '%')}
          ${color('linkInk', 'Link Domain Color')}
          ${range('hintSize', 'Shortcut Hint Size', 7.5, 13, 0.5, 'px')}
        </div>
      `;
    } else if (tab === 'chrome') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Card Footer &amp; Hover Action Icons</div>
          ${range('footerH', 'Footer Height', 12, 26, 1, 'px')}
          ${range('contentFooterGap', 'Content-Footer Gap', 2, 18, 1, 'px')}
          ${range('sourceIconSize', 'Source Icon Size', 10, 22, 0.5, 'px')}
          ${range('sourceIconRadiusRatio', 'Source Icon Radius', 0, 50, 2, '%')}
          ${range('actionBtnSize', 'Hover Button Size', 20, 40, 1, 'px')}
          ${range('actionIconSize', 'Hover Icon Size', 11, 24, 1, 'px')}
          ${range('hoverScrimAlpha', 'Media Hover Scrim', 0, 95, 2, '%')}
          ${color('starOnColor', 'Favorite Star Color')}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Category Pills &amp; Search Bar</div>
          ${range('tabHeight', 'Pill Height', 20, 38, 1, 'px')}
          ${range('tabRadius', 'Pill Corner Radius', 4, 20, 1, 'px')}
          ${range('tabPadX', 'Pill Horizontal Pad', 6, 20, 1, 'px')}
          ${range('tabGap', 'Pill Gap', 2, 14, 1, 'px')}
          ${range('tabFontSize', 'Pill Font Size', 9, 15, 0.5, 'px')}
          ${range('tabFontWeight', 'Pill Font Weight', 400, 800, 50, '')}
          ${range('tabCountSize', 'Pill Count Size', 8, 13, 0.5, 'px')}
          ${color('tabBg', 'Inactive Pill Bg')}
          ${color('tabActiveBg', 'Active Pill Bg')}
          ${color('tabActiveFg', 'Active Pill Ink')}
          ${range('searchHeight', 'Search Row Height', 20, 38, 1, 'px')}
          ${range('searchFontSize', 'Search Font Size', 10, 17, 0.5, 'px')}
        </div>
      `;
    } else if (tab === 'media') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Images, Videos &amp; Link Thumbnails</div>
          ${seg('imageFit', 'Image Fit', [['cover', 'Cover'], ['contain', 'Contain']])}
          ${range('imageInset', 'Image Inner Inset', 0, 12, 1, 'px')}
          ${range('imageInnerRadius', 'Inset Image Radius', 0, 16, 1, 'px')}
          ${range('photoScrimOpacity', 'Photo Bottom Scrim', 0, 100, 2, '%')}
          ${range('linkScrimOpacity', 'Link Preview Scrim', 0, 100, 2, '%')}
          ${range('playBadgeSize', 'Video Play Badge', 18, 48, 1, 'px')}
          ${range('playBadgeAlpha', 'Play Badge Bg Alpha', 10, 95, 2, '%')}
        </div>
        <div class="lab-section">
          <div class="lab-section-title">Files, Colors, Text &amp; Secrets</div>
          ${range('fileGlyphSize', 'File Watermark Size', 40, 128, 2, 'px')}
          ${range('fileGlyphAlpha', 'File Glyph Opacity', 0, 80, 2, '%')}
          ${range('fileGlowAlpha', 'File Corner Glow', 0, 60, 2, '%')}
          ${range('colorHexDelta', 'Color Hex Size Delta', -2, 6, 0.5, 'px')}
          ${toggle('colorShowRgb', 'Show RGB on Color Cards')}
          ${toggle('showTextTypeLabel', 'Show "Text" Label on Text Cards')}
          ${range('secretDotsSpacing', 'Secret Dots Tracking', 0, 5, 0.25, 'px')}
        </div>
      `;
    } else if (tab === 'preview') {
      html = `
        <div class="lab-section">
          <div class="lab-section-title">Attached Preview Panel</div>
          <div class="lab-row">
            <label>Open Sample Preview</label>
            <div class="seg-group">
              <button class="seg-btn" data-open-prev="c-img-landscape">Img</button>
              <button class="seg-btn" data-open-prev="c-video">Vid</button>
              <button class="seg-btn" data-open-prev="c-color-blue">Col</button>
              <button class="seg-btn" data-open-prev="c-link-preview">Link</button>
              <button class="seg-btn" data-open-prev="c-secret-api">Sec</button>
            </div>
          </div>
          <div class="lab-row">
            <label>Video Preview State</label>
            <div class="seg-group">
              <button class="seg-btn" data-vid-state="idle">Idle</button>
              <button class="seg-btn" data-vid-state="playing">Play</button>
              <button class="seg-btn" data-vid-state="loading">Load</button>
              <button class="seg-btn" data-vid-state="unsupported">Unsup</button>
            </div>
          </div>
          ${range('previewGap', 'Gap from Shelf', 2, 24, 1, 'px')}
          ${range('previewRadius', 'Panel Radius', 6, 30, 1, 'px')}
          ${range('previewPad', 'Panel Padding', 6, 24, 1, 'px')}
          ${range('previewMediaRadius', 'Media Frame Radius', 0, 20, 1, 'px')}
          ${range('previewBodySize', 'Body Font Size', 10, 18, 0.5, 'px')}
          ${range('previewMaxHeight', 'Max Panel Height', 260, 720, 10, 'px')}
        </div>
      `;
    }

    els.labBody.innerHTML = html;
    bindLabControls();
  }

  function bindLabControls() {
    els.labBody.querySelectorAll('[data-preset]').forEach((btn) => {
      btn.addEventListener('click', () => applyNamedPreset(btn.dataset.preset));
    });

    els.labBody.querySelectorAll('[data-seg]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const key = btn.dataset.seg;
        let val = btn.dataset.val;
        if (val === 'true') val = true;
        else if (val === 'false') val = false;
        else if (!Number.isNaN(Number(val)) && ['shelfTier', 'cardSizePreset'].includes(key)) val = Number(val);

        if (key === 'cardSizePreset') return applyCardSizePreset(val);
        if (key === 'theme') return applyThemePreset(val);
        if (key === 'floating') {
          state.tokens.floating = val;
          state.tokens.panelRadius = val ? 20 : 24;
          state.tokens.panelBorderWidth = val ? 1 : 0;
          state.tokens.panelShadowBlur = val ? 9 : (isLight() ? 10 : 0);
          saveTokens();
          renderShelf();
          renderLabBody();
          return;
        }
        if (key === 'mode' && val === 'stack' && state.stackIds.length === 0) {
          state.stackIds = state.items.slice(0, 3).map((i) => i.id);
          state.stackArmed = true;
        }
        setToken(key, val);
        renderLabBody();
      });
    });

    els.labBody.querySelectorAll('[data-range]').forEach((inp) => {
      inp.addEventListener('input', () => {
        const key = inp.dataset.range;
        const unit = inp.dataset.unit || '';
        const v = Number(inp.value);
        const lbl = document.getElementById(`val-${key}`);
        if (lbl) lbl.textContent = `${v}${unit}`;
        setToken(key, v);
      });
    });

    els.labBody.querySelectorAll('[data-color]').forEach((inp) => {
      inp.addEventListener('input', () => {
        const key = inp.dataset.color;
        const lbl = document.getElementById(`val-${key}`);
        if (lbl) lbl.textContent = inp.value;
        setToken(key, inp.value);
      });
    });

    els.labBody.querySelectorAll('[data-toggle]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const key = btn.dataset.toggle;
        setToken(key, !state.tokens[key]);
        renderLabBody();
      });
    });

    els.labBody.querySelectorAll('[data-select]').forEach((sel) => {
      sel.addEventListener('change', () => setToken(sel.dataset.select, sel.value));
    });

    els.labBody.querySelectorAll('[data-open-prev]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.preview.open = false;
        openPreview(btn.dataset.openPrev);
      });
    });

    els.labBody.querySelectorAll('[data-vid-state]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const st = btn.dataset.vidState;
        state.preview.open = false;
        openPreview('c-video');
        state.preview.videoState = st;
        state.preview.videoStarted = st === 'playing' || st === 'loading';
        state.preview.videoPlaying = st === 'playing';
        renderPreview();
      });
    });

    els.labBody.querySelectorAll('[data-sim]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const sim = btn.dataset.sim;
        if (sim === 'toast') {
          showToast('Deleted item', 'deleted', 'Undo', () => showToast('Restored item', 'success'));
        } else if (sim === 'send-pill') {
          if (!state.sendStatus.active) {
            Object.assign(state.sendStatus, { active: true, stateLabel: 'Sending to Pixel 8…', progress: 0.64, isDone: false, isError: false, finished: false });
          } else if (!state.sendStatus.isDone && !state.sendStatus.isError) {
            Object.assign(state.sendStatus, { stateLabel: 'Sent to Pixel 8', progress: 1, isDone: true, isError: false, finished: true });
          } else if (state.sendStatus.isDone) {
            Object.assign(state.sendStatus, { stateLabel: "Couldn't send to Pixel 8", isDone: false, isError: true, finished: true });
          } else {
            state.sendStatus.active = false;
          }
          renderShelf();
        } else if (sim === 'notch') {
          const order = ['received', 'sent', 'queued', 'error'];
          if (!state.statusNotch.visible) {
            state.statusNotch.visible = true;
            state.statusNotch.kind = 'received';
          } else {
            const next = order.indexOf(state.statusNotch.kind) + 1;
            if (next >= order.length) state.statusNotch.visible = false;
            else state.statusNotch.kind = order[next];
          }
          renderStatusNotch();
        }
      });
    });
  }

  function buildSlintDiffText() {
    const diffs = {};
    for (const k of Object.keys(D.SLINT_DEFAULTS)) {
      if (state.tokens[k] !== D.SLINT_DEFAULTS[k]) {
        diffs[k] = { from: D.SLINT_DEFAULTS[k], to: state.tokens[k] };
      }
    }
    const keys = Object.keys(diffs);
    if (keys.length === 0) {
      return '// All tokens currently match Slint 1:1 defaults exactly.\n// Tweak any sliders in Shelf Lab and click Export again!';
    }
    const lines = [
      `// ${keys.length} modified token(s) vs. Slipstream Slint 1:1 defaults`,
      '',
      '/* Quick Reference (token: default -> new) */',
    ];
    for (const k of keys) {
      lines.push(`// ${k}: ${JSON.stringify(diffs[k].from)} -> ${JSON.stringify(diffs[k].to)}`);
    }
    lines.push('', '/* JSON Snapshot */', JSON.stringify(
      Object.fromEntries(keys.map((k) => [k, diffs[k].to])),
      null,
      2
    ));
    return lines.join('\n');
  }

  function capitalize(s) {
    return s ? s.charAt(0).toUpperCase() + s.slice(1) : '';
  }

  function updateClock() {
    const now = new Date();
    const time = now.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    const date = now.toLocaleDateString();
    if (els.taskbarClock) {
      els.taskbarClock.innerHTML = `<div>${time}</div><div style="opacity:0.72;font-size:10.5px;">${date}</div>`;
    }
  }

  // ── Global Bindings & Keyboard Shortcuts ───────────────────────────────────
  function init() {
    els.labFabIcon.innerHTML = I.sliders();

    const toggleShelf = () => {
      state.shelfOpen = !state.shelfOpen;
      els.toggleShelfFab.textContent = state.shelfOpen ? 'Hide Shelf' : 'Show Shelf';
      els.taskbarShelfBtn.classList.toggle('active', state.shelfOpen);
      applyTokens();
      renderPreview();
    };

    els.toggleShelfFab.addEventListener('click', toggleShelf);
    els.taskbarShelfBtn.addEventListener('click', toggleShelf);

    els.labFab.addEventListener('click', () => {
      state.labOpen = !state.labOpen;
      els.labDrawer.classList.toggle('open', state.labOpen);
      if (state.labOpen) renderLabBody();
    });
    els.labCloseBtn.addEventListener('click', () => {
      state.labOpen = false;
      els.labDrawer.classList.remove('open');
    });
    els.labSwapCornerBtn.addEventListener('click', () => {
      state.labCornerLeft = !state.labCornerLeft;
      applyTokens();
    });
    els.labTabs.addEventListener('click', (e) => {
      const tabBtn = e.target.closest('.lab-tab');
      if (!tabBtn) return;
      state.labTab = tabBtn.dataset.tab;
      els.labTabs.querySelectorAll('.lab-tab').forEach((b) => b.classList.toggle('active', b === tabBtn));
      renderLabBody();
    });

    els.labResetBtn.addEventListener('click', () => {
      applyNamedPreset('slint');
      showToast('Reset to Slint 1:1 defaults', 'info');
    });

    els.labExportBtn.addEventListener('click', () => {
      els.exportCode.textContent = buildSlintDiffText();
      els.exportBackdrop.style.display = 'flex';
    });
    els.exportCloseBtn.addEventListener('click', () => { els.exportBackdrop.style.display = 'none'; });
    els.exportBackdrop.addEventListener('click', (e) => {
      if (e.target === els.exportBackdrop) els.exportBackdrop.style.display = 'none';
    });
    els.exportCopyBtn.addEventListener('click', () => {
      if (navigator.clipboard) navigator.clipboard.writeText(els.exportCode.textContent).catch(() => {});
      els.exportCopyBtn.textContent = 'Copied!';
      setTimeout(() => { els.exportCopyBtn.textContent = 'Copy to Clipboard'; }, 1200);
    });

    els.ctxBackdrop.addEventListener('click', closeCtxMenu);
    els.ctxBackdrop.addEventListener('contextmenu', (e) => { e.preventDefault(); closeCtxMenu(); });
    els.statusNotchHost.addEventListener('click', () => {
      state.statusNotch.visible = false;
      if (!state.shelfOpen) toggleShelf();
      renderStatusNotch();
    });

    // Global keyboard shortcuts matching app.slint
    window.addEventListener('keydown', (e) => {
      const inInput = ['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement.tagName);

      if (e.key === 'Control' || e.key === 'Meta') {
        if (!state.ctrlHeld) {
          state.ctrlHeld = true;
          renderShelf();
        }
      }
      if (e.altKey && e.code === 'Space') {
        e.preventDefault();
        toggleShelf();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key >= '1' && e.key <= '9' && !inInput) {
        const items = getFilteredItems();
        const target = items[Number(e.key) - 1];
        if (target) { e.preventDefault(); copyCard(target.id); }
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n' && !inInput) {
        e.preventDefault();
        openEditor(null, false);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && state.preview.editing) {
        e.preventDefault();
        savePreviewEdit();
        return;
      }
      if (e.key === 'Escape') {
        if (els.exportBackdrop.style.display !== 'none') { els.exportBackdrop.style.display = 'none'; return; }
        if (state.ctxMenu) { closeCtxMenu(); return; }
        if (state.showAbout) { state.showAbout = false; renderShelf(); return; }
        if (state.preview.open) { closePreview(); return; }
        if (state.selectedIds.length > 1) { state.selectedIds = []; renderShelf(); return; }
        return;
      }
      if (inInput) return;

      const items = getFilteredItems();
      const prevKey = isVertical() ? 'ArrowUp' : 'ArrowLeft';
      const nextKey = isVertical() ? 'ArrowDown' : 'ArrowRight';
      if (e.key === prevKey || e.key === nextKey) {
        if (items.length === 0) return;
        e.preventDefault();
        state.keyboardNav = true;
        const delta = e.key === nextKey ? 1 : -1;
        state.focusedIndex = clamp((state.focusedIndex < 0 ? 0 : state.focusedIndex + delta), 0, items.length - 1);
        state.selectedIds = [items[state.focusedIndex].id];
        renderShelf();
        const cardEl = els.notchBody.querySelector(`[data-card-idx="${state.focusedIndex}"]`);
        if (cardEl) cardEl.scrollIntoView({ behavior: 'smooth', block: 'nearest', inline: 'nearest' });
      } else if (e.key === ' ') {
        const id = state.selectedIds[0] || (items[Math.max(0, state.focusedIndex)] && items[Math.max(0, state.focusedIndex)].id);
        if (id) { e.preventDefault(); openPreview(id); }
      } else if (e.key === 'Enter' && state.selectedIds.length > 0) {
        e.preventDefault();
        copyCard(state.selectedIds[0]);
      } else if (e.key === 'Tab') {
        const jump = findSearchJumpCategory();
        if (jump) {
          e.preventDefault();
          state.activeTabId = jump.id;
          state.searchQuery = '';
          renderShelf();
        }
      }
    });

    window.addEventListener('keyup', (e) => {
      if (e.key === 'Control' || e.key === 'Meta') {
        if (state.ctrlHeld) {
          state.ctrlHeld = false;
          renderShelf();
        }
      }
    });

    window.addEventListener('mousemove', (e) => {
      if (!activePanDrag) return;
      state.preview.panX = clamp(activePanDrag.ox + (e.clientX - activePanDrag.sx), -220, 220);
      state.preview.panY = clamp(activePanDrag.oy + (e.clientY - activePanDrag.sy), -160, 160);
      const img = document.getElementById('prevMediaImg');
      if (img) img.style.transform = `translate(${state.preview.panX}px, ${state.preview.panY}px) scale(${state.preview.zoom})`;
    });
    window.addEventListener('mouseup', () => { activePanDrag = null; });

    window.addEventListener('resize', () => {
      applyTokens();
      updateScrollFades();
    });

    updateClock();
    setInterval(updateClock, 30000);
    renderShelf();
  }

  init();
})();
