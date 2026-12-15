// Sample dataset, procedural offline artwork thumbnails, category color presets, and exact Slint
// theme & card metric formulas ported from crates/cloudwind-shelf-ui/ui/theme.slint and adapter.rs.

(function () {
  function svgDataUrl(svgStr) {
    return 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svgStr.trim());
  }

  // Crisp offline artwork for image, video, link preview, and favicon cards
  const ART = {
    alpineLandscape: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 380">
        <defs>
          <linearGradient id="sky" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#3c73b8"/>
            <stop offset="52%" stop-color="#8bb1d7"/>
            <stop offset="84%" stop-color="#f3dfc0"/>
            <stop offset="100%" stop-color="#f7e6c9"/>
          </linearGradient>
          <radialGradient id="sun" cx="72%" cy="62%" r="36%">
            <stop offset="0%" stop-color="#fff8d8" stop-opacity="0.95"/>
            <stop offset="45%" stop-color="#fae1b4" stop-opacity="0.45"/>
            <stop offset="100%" stop-color="#fae1b4" stop-opacity="0"/>
          </radialGradient>
        </defs>
        <rect width="640" height="380" fill="url(#sky)"/>
        <rect width="640" height="380" fill="url(#sun)"/>
        <path d="M0 265 Q100 220 205 245 T420 232 T640 248 L640 380 L0 380 Z" fill="#6b9660"/>
        <path d="M0 292 Q130 245 270 282 T515 262 T640 278 L640 380 L0 380 Z" fill="#4f833e"/>
        <path d="M0 326 Q175 288 345 316 T640 298 L640 380 L0 380 Z" fill="#326328"/>
      </svg>
    `),

    uiShot: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 420">
        <defs>
          <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stop-color="#2b456d"/>
            <stop offset="55%" stop-color="#1d2d4a"/>
            <stop offset="100%" stop-color="#111a2c"/>
          </linearGradient>
        </defs>
        <rect width="640" height="420" fill="url(#bg)"/>
        <rect x="64" y="42" width="512" height="336" rx="18" fill="#182235" stroke="#ffffff" stroke-opacity="0.14" stroke-width="2"/>
        <rect x="64" y="42" width="512" height="44" rx="18" fill="#23314c"/>
        <circle cx="94" cy="64" r="6" fill="#ff5f57"/>
        <circle cx="116" cy="64" r="6" fill="#febc2e"/>
        <circle cx="138" cy="64" r="6" fill="#28c840"/>
        <rect x="96" y="114" width="128" height="232" rx="10" fill="#222f47"/>
        <rect x="246" y="114" width="298" height="68" rx="10" fill="#2b3d5c"/>
        <rect x="246" y="198" width="184" height="22" rx="6" fill="#5e87c7" fill-opacity="0.65"/>
        <rect x="246" y="234" width="268" height="16" rx="5" fill="#7c98bf" fill-opacity="0.35"/>
        <rect x="246" y="262" width="224" height="16" rx="5" fill="#7c98bf" fill-opacity="0.28"/>
        <rect x="246" y="298" width="120" height="34" rx="17" fill="#0a84ff"/>
      </svg>
    `),

    portraitArch: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 380 540">
        <defs>
          <linearGradient id="pbg" x1="0" y1="0" x2="0.8" y2="1">
            <stop offset="0%" stop-color="#f2c49b"/>
            <stop offset="48%" stop-color="#d4846a"/>
            <stop offset="100%" stop-color="#3c3752"/>
          </linearGradient>
        </defs>
        <rect width="380" height="540" fill="url(#pbg)"/>
        <path d="M70 540 L70 210 A120 120 0 0 1 310 210 L310 540 Z" fill="#1e1b2e" fill-opacity="0.72"/>
        <path d="M112 540 L112 240 A78 78 0 0 1 268 240 L268 540 Z" fill="#f7dec2" fill-opacity="0.28"/>
        <circle cx="190" cy="218" r="46" fill="#fff2d6" fill-opacity="0.85"/>
      </svg>
    `),

    videoPoster: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360">
        <defs>
          <linearGradient id="vbg" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stop-color="#271f2b"/>
            <stop offset="45%" stop-color="#473348"/>
            <stop offset="100%" stop-color="#1d2433"/>
          </linearGradient>
        </defs>
        <rect width="640" height="360" fill="url(#vbg)"/>
        <rect x="26" y="24" width="588" height="312" rx="14" fill="#231f1e"/>
        <rect x="26" y="24" width="96" height="312" rx="14" fill="#2f2a27"/>
        <rect x="44" y="54" width="60" height="14" rx="4" fill="#a25a3c"/>
        <rect x="144" y="54" width="212" height="118" rx="8" fill="#a98356"/>
        <rect x="374" y="54" width="212" height="118" rx="8" fill="#638748"/>
        <rect x="144" y="190" width="212" height="118" rx="8" fill="#825695"/>
        <rect x="374" y="190" width="212" height="118" rx="8" fill="#c68f38" stroke="#f0c27a" stroke-width="4"/>
      </svg>
    `),

    linkOgDock: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360">
        <defs>
          <linearGradient id="og1" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stop-color="#f7f4ec"/>
            <stop offset="50%" stop-color="#dce4ee"/>
            <stop offset="100%" stop-color="#7c8ea8"/>
          </linearGradient>
        </defs>
        <rect width="640" height="360" fill="url(#og1)"/>
        <rect x="92" y="72" width="456" height="156" rx="28" fill="#151923" fill-opacity="0.88"/>
        <rect x="122" y="102" width="120" height="96" rx="16" fill="#3282f6"/>
        <rect x="260" y="102" width="120" height="96" rx="16" fill="#28c76f"/>
        <rect x="398" y="102" width="120" height="96" rx="16" fill="#ff9f43"/>
      </svg>
    `),

    linkOgPurple: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360">
        <defs>
          <linearGradient id="og2" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stop-color="#3c2661"/>
            <stop offset="50%" stop-color="#6b44a8"/>
            <stop offset="100%" stop-color="#191229"/>
          </linearGradient>
        </defs>
        <rect width="640" height="360" fill="url(#og2)"/>
        <circle cx="510" cy="70" r="140" fill="#c084fc" fill-opacity="0.24"/>
        <rect x="64" y="64" width="210" height="24" rx="12" fill="#ffffff" fill-opacity="0.22"/>
        <rect x="64" y="106" width="380" height="34" rx="8" fill="#ffffff" fill-opacity="0.85"/>
        <rect x="64" y="156" width="290" height="18" rx="6" fill="#ffffff" fill-opacity="0.4"/>
      </svg>
    `),

    faviconLinear: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
        <circle cx="16" cy="16" r="14" fill="#5e6ad2"/>
        <path d="M8 18 L14 24 M7 13 L19 25 M10 9 L23 22 M15 8 L24 17" stroke="#fff" stroke-width="2.2" stroke-linecap="round"/>
      </svg>
    `),

    faviconGithub: svgDataUrl(`
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
        <circle cx="16" cy="16" r="14" fill="#24292f"/>
        <circle cx="16" cy="14" r="6" fill="#ffffff"/>
        <rect x="11" y="19" width="10" height="7" rx="3" fill="#ffffff"/>
      </svg>
    `),

    svgSample: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">\n  <path d="M4 17 L10 11 L14 15 L20 7"/>\n  <path d="M15 7 H20 V12"/>\n</svg>`,
  };

  // Exact category color presets from crates/cloudwind-shelf-core/src/model.rs
  const CATEGORY_COLORS_MUTED = [
    { name: 'Navy', hex: '#1A2B45' },
    { name: 'Wine', hex: '#3E1D24' },
    { name: 'Forest', hex: '#1B3526' },
    { name: 'Bronze', hex: '#3C2A16' },
    { name: 'Plum', hex: '#2E2042' },
    { name: 'Deep Teal', hex: '#163538' },
  ];

  const CATEGORY_COLORS_TONAL = [
    { name: 'Blue', hex: '#1E56A0' },
    { name: 'Red', hex: '#8F2838' },
    { name: 'Green', hex: '#1E6B42' },
    { name: 'Amber', hex: '#8F5414' },
    { name: 'Purple', hex: '#6038A0' },
    { name: 'Teal', hex: '#146A73' },
  ];

  const LIGHT_MUTED_MAP = {
    '#24323C': { bg: '#DCE5EC', hover: '#CEDAE4', fg: '#1C2C38', count: '#415666', name: 'Slate' },
    '#1A2B45': { bg: '#DCE6F7', hover: '#CCDDF4', fg: '#15325E', count: '#385580' },
    '#3E1D24': { bg: '#F6DFE4', hover: '#F0CED6', fg: '#6B1D2F', count: '#873D4D' },
    '#1B3526': { bg: '#DAF0E3', hover: '#C8E7D5', fg: '#154C2E', count: '#346B4C' },
    '#3C2A16': { bg: '#F4E7D6', hover: '#EDD9BF', fg: '#5C3B14', count: '#7A582F' },
    '#2E2042': { bg: '#EAE1F7', hover: '#DDD0F2', fg: '#3F236B', count: '#5D418A' },
    '#163538': { bg: '#D7EEEF', hover: '#C4E5E7', fg: '#10494E', count: '#30686E' },
  };

  function parseHex(hex) {
    if (!hex || typeof hex !== 'string') return null;
    const h = hex.trim().replace(/^#/, '');
    if (h.length !== 6) return null;
    const n = parseInt(h, 16);
    if (Number.isNaN(n)) return null;
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }

  function toHex(r, g, b) {
    return '#' + [r, g, b].map((c) => Math.max(0, Math.min(255, Math.round(c))).toString(16).padStart(2, '0')).join('').toUpperCase();
  }

  // Exact WCAG relative luminance threshold (0.36) from crates/cloudwind-shelf-ui/src/format.rs
  function prefersDarkText(hex, bgRgb) {
    const rgb = parseHex(hex);
    if (!rgb) return false;
    const bg = bgRgb || [26, 26, 28];
    const lin = (c) => {
      const s = c / 255;
      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    const lum = 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
    return lum > 0.36;
  }

  function brightenHex(hex, amount) {
    const rgb = parseHex(hex);
    if (!rgb) return hex;
    return toHex(
      rgb[0] + (255 - rgb[0]) * amount,
      rgb[1] + (255 - rgb[1]) * amount,
      rgb[2] + (255 - rgb[2]) * amount
    );
  }

  function colorFormats(hex) {
    const rgb = parseHex(hex) || [0, 128, 255];
    const [r, g, b] = rgb;
    const rf = r / 255, gf = g / 255, bf = b / 255;
    const max = Math.max(rf, gf, bf), min = Math.min(rf, gf, bf);
    const l = (max + min) / 2;
    const d = max - min;
    let h = 0, s = 0;
    if (d > 1e-6) {
      s = d / (1 - Math.abs(2 * l - 1));
      if (max === rf) h = 60 * (((gf - bf) / d + 6) % 6);
      else if (max === gf) h = 60 * ((bf - rf) / d + 2);
      else h = 60 * ((rf - gf) / d + 4);
    }
    const k = 1 - Math.max(rf, gf, bf);
    let c = 0, m = 0, y = 0;
    if (k < 0.9999) {
      c = (1 - rf - k) / (1 - k);
      m = (1 - gf - k) / (1 - k);
      y = (1 - bf - k) / (1 - k);
    }
    // Exact row order from crates/cloudwind-shelf-ui/src/preview_view.rs lines 1763-1768
    return [
      { label: 'HEX', value: hex.toUpperCase() },
      { label: 'RGB', value: `rgb(${r}, ${g}, ${b})` },
      { label: 'CMYK', value: `cmyk(${Math.round(c * 100)}%, ${Math.round(m * 100)}%, ${Math.round(y * 100)}%, ${Math.round(k * 100)}%)` },
      { label: 'HSL', value: `hsl(${Math.round(h)}, ${Math.round(s * 100)}%, ${Math.round(l * 100)}%)` },
    ];
  }

  function resolveCategoryPillColors(hex, isLight) {
    if (!hex) return null;
    const canon = hex.toUpperCase();
    const rgb = parseHex(canon);
    if (!rgb) return null;
    const [r, g, b] = rgb;
    if (isLight) {
      if (LIGHT_MUTED_MAP[canon]) return LIGHT_MUTED_MAP[canon];
      const hover = toHex(r * 0.88, g * 0.88, b * 0.88);
      const darkText = prefersDarkText(canon);
      return {
        bg: canon,
        hover,
        fg: darkText ? '#141418' : '#FFFFFF',
        count: darkText ? '#464650' : 'rgba(255,255,255,0.8)',
      };
    }
    const hover = toHex(r + (255 - r) * 0.14, g + (255 - g) * 0.14, b + (255 - b) * 0.14);
    const darkText = prefersDarkText(canon);
    return {
      bg: canon,
      hover,
      fg: darkText ? 'rgba(0,0,0,0.92)' : 'rgba(255,255,255,0.94)',
      count: darkText ? 'rgba(0,0,0,0.55)' : 'rgba(255,255,255,0.6)',
    };
  }

  function swatchName(hex) {
    if (!hex) return 'None';
    const up = hex.toUpperCase();
    if (up === '#24323C') return 'Slate';
    const found = CATEGORY_COLORS_MUTED.concat(CATEGORY_COLORS_TONAL).find((c) => c.hex === up);
    return found ? found.name : up;
  }

  // Exact CardMetrics table from crates/cloudwind-shelf-ui/ui/theme.slint + card.slint
  const CARD_SIZE_PRESETS = {
    0: { name: 'Small', width: 156, height: 112, gap: 10, radius: 12, pad: 10, bodySize: 11, bodyLine: 14.7, labelSize: 9.5, footerH: 14, icon: 13, metaSize: 9.5, hintSize: 8.5, glyph: 66, glyphStroke: 1.5, lockSize: 11, footerGap: 5, button: 26, buttonIcon: 15, contentGap: 6, metaSpacing: 2, linkLogo: 13, playBadge: 24 },
    1: { name: 'Medium', width: 172, height: 122, gap: 11, radius: 13, pad: 11, bodySize: 11.5, bodyLine: 15.3, labelSize: 10, footerH: 15, icon: 13.5, metaSize: 10, hintSize: 9, glyph: 73, glyphStroke: 1.65, lockSize: 12, footerGap: 6, button: 28, buttonIcon: 16, contentGap: 7, metaSpacing: 3, linkLogo: 14, playBadge: 26 },
    2: { name: 'Default', width: 188, height: 132, gap: 12, radius: 14, pad: 12, bodySize: 12, bodyLine: 16, labelSize: 10, footerH: 16, icon: 14, metaSize: 10, hintSize: 9, glyph: 80, glyphStroke: 1.75, lockSize: 12, footerGap: 6, button: 30, buttonIcon: 18, contentGap: 8, metaSpacing: 3, linkLogo: 15, playBadge: 28 },
    3: { name: 'Large', width: 228, height: 164, gap: 14, radius: 16, pad: 14, bodySize: 13, bodyLine: 17.4, labelSize: 11, footerH: 18, icon: 16, metaSize: 11, hintSize: 9.5, glyph: 98, glyphStroke: 2.0, lockSize: 13, footerGap: 6, button: 32, buttonIcon: 20, contentGap: 8, metaSpacing: 3, linkLogo: 16, playBadge: 34 },
  };

  const SHELF_TIERS = {
    0: { name: 'XS', rowMaxW: 640, rowHDelta: -12, sideWDelta: -32, sideMaxL: 680, compactCards: 4 },
    1: { name: 'S', rowMaxW: 780, rowHDelta: -6, sideWDelta: -16, sideMaxL: 860, compactCards: 4 },
    2: { name: 'M', rowMaxW: 920, rowHDelta: 0, sideWDelta: 0, sideMaxL: 1100, compactCards: 4 },
    3: { name: 'L', rowMaxW: 1120, rowHDelta: 12, sideWDelta: 44, sideMaxL: 1240, compactCards: 5 },
    4: { name: 'XL', rowMaxW: 1320, rowHDelta: 24, sideWDelta: 96, sideMaxL: 1400, compactCards: 6 },
  };

  const FILE_COLORS = {
    dark: {
      pdf: '#ff6f61', doc: '#5c9dff', sheet: '#45c27f', slides: '#ff9a52',
      text: '#a9b0bc', audio: '#c486ff', video: '#ff72b0', archive: '#e3b64f',
      image: '#40c8c0', code: '#8f92ff', app: '#94aac6', other: '#8e8e96',
    },
    light: {
      pdf: '#c8281c', doc: '#1758c4', sheet: '#137443', slides: '#b84a06',
      text: '#4a5260', audio: '#7833b8', video: '#b81d66', archive: '#8c6200',
      image: '#0c716b', code: '#4448c8', app: '#3b597d', other: '#565660',
    },
  };

  const INITIAL_CATEGORIES = [
    { id: 'grain', name: 'Grain', colorHex: '#24323C', privateCat: false },
    { id: 'prompts', name: 'Prompts', colorHex: '#1A2B45', privateCat: false },
    { id: 'colors', name: 'Colors', colorHex: '#1E56A0', privateCat: false },
    { id: 'assets', name: 'Assets', colorHex: '#1B3526', privateCat: false },
    { id: 'inspirations', name: 'Inspirations', colorHex: '#6038A0', privateCat: false },
    { id: 'vault', name: 'Vault', colorHex: '#3E1D24', privateCat: true },
  ];

  const INITIAL_DEVICES = [
    { id: 'pixel-8', alias: 'Pixel 8', deviceType: 'mobile', online: true, sendable: true, selected: true },
    { id: 'mbp', alias: 'MacBook Pro', deviceType: 'laptop', online: true, sendable: true, selected: false },
    { id: 'ipad', alias: 'iPad Air', deviceType: 'mobile', online: false, sendable: false, selected: false },
  ];

  // Comprehensive card showcase covering EVERY single card kind & edge case in Slipstream
  const INITIAL_ITEMS = [
    {
      id: 'c-text-cmd',
      kind: 'text',
      title: '',
      customTitle: '',
      bodyText: 'cargo test --workspace --exclude cloudwind-desktop',
      isCode: true,
      relativeTime: '1 min ago',
      sourceName: 'Windows Terminal',
      sourceMonogram: '>_',
      sourceBadgeColor: '#2d2d34',
      sourceGlyph: '',
      favorite: true,
      categoryId: 'prompts',
      isQuickSend: false,
      dimsText: '52 chars',
    },
    {
      id: 'c-img-landscape',
      kind: 'image',
      title: 'alpine-sunrise.png',
      customTitle: '',
      thumbnail: ART.alpineLandscape,
      dimsText: '2400 × 1340',
      sizeText: '276 KB',
      relativeTime: '3 min ago',
      sourceName: 'Photos',
      sourceMonogram: 'Ph',
      sourceBadgeColor: '#2482f6',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'assets',
      isQuickSend: false,
    },
    {
      id: 'c-color-blue',
      kind: 'color',
      title: '#0080FF',
      customTitle: '',
      subtitle: 'rgb(0, 128, 255)',
      swatchColor: '#0080FF',
      swatchDarkText: false,
      relativeTime: '6 min ago',
      sourceName: 'Figma',
      sourceMonogram: 'Fg',
      sourceBadgeColor: '#a259ff',
      sourceGlyph: '',
      favorite: true,
      categoryId: 'colors',
      isQuickSend: false,
    },
    {
      id: 'c-link-preview',
      kind: 'link',
      linkArtwork: 'preview',
      title: 'linear.app',
      subtitle: 'A useful Dock for live widgets and fast clipboard recall',
      customTitle: '',
      linkUrl: 'https://linear.app/method/principles',
      linkDescription: 'Practices for building high-craft desktop software with low latency, crisp visual hierarchy, and keyboard-first workflows.',
      thumbnail: ART.linkOgDock,
      relativeTime: '9 min ago',
      sourceName: 'Edge',
      sourceMonogram: 'Ed',
      sourceBadgeColor: '#1d76db',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'inspirations',
      isQuickSend: false,
    },
    {
      id: 'c-video',
      kind: 'video',
      title: 'shelf-interactions-demo.mp4',
      customTitle: '',
      thumbnail: ART.videoPoster,
      dimsText: '1920 × 1080',
      durationText: '1:23',
      sizeText: '12.4 MB',
      relativeTime: '12 min ago',
      sourceName: 'Screen Recorder',
      sourceMonogram: 'SR',
      sourceBadgeColor: '#d93f56',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'assets',
      isQuickSend: false,
    },
    {
      id: 'c-json-file',
      kind: 'file',
      title: 'shelf-design-tokens.json',
      customTitle: '',
      fileExt: 'JSON',
      fileFamily: 'code',
      sizeText: '18.4 KB',
      bodyText: '{\n  "panelBg": "#000000",\n  "cardBg": "#1a1a1c",\n  "cardRadius": 14,\n  "cardWidth": 188,\n  "cardHeight": 132,\n  "bodySize": 12,\n  "bodyLine": 16,\n  "accent": "#0a84ff"\n}',
      isCode: true,
      relativeTime: '15 min ago',
      sourceName: 'VS Code',
      sourceMonogram: 'VS',
      sourceBadgeColor: '#007acc',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'grain',
      isQuickSend: false,
    },
    {
      id: 'c-secret-api',
      kind: 'text',
      secretConcealed: true,
      secretLabel: 'API key',
      secretKept: true,
      customTitle: 'Google API key',
      bodyText: 'AIzaSyD4k9-SlipstreamDemoKey-8x7Q2vP9mN1rT6wL',
      relativeTime: '18 min ago',
      sourceName: 'Chrome',
      sourceMonogram: 'Ch',
      sourceBadgeColor: '#e59a0e',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'vault',
      isQuickSend: false,
    },
    {
      id: 'c-secret-dots',
      kind: 'text',
      secretConcealed: true,
      secretLabel: 'Password',
      secretKept: false,
      customTitle: '',
      bodyText: 'tr0ub4dor&3-correct-horse-battery-staple',
      relativeTime: '4 min ago',
      ttlText: 'Expires in 56m',
      ttlUrgent: false,
      sourceName: 'Brave',
      sourceMonogram: 'Br',
      sourceBadgeColor: '#6366f1',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'vault',
      isQuickSend: false,
    },
    {
      id: 'c-secret-file',
      kind: 'file',
      secretConcealed: true,
      protectedFile: true,
      secretLabel: 'Protected file',
      secretKept: true,
      title: 'tax-return-2025.pdf',
      customTitle: 'tax-return-2025.pdf',
      fileExt: 'PDF',
      fileFamily: 'pdf',
      sizeText: '1.2 MB',
      relativeTime: '20 min ago',
      sourceName: 'File Explorer',
      sourceMonogram: 'Ex',
      sourceBadgeColor: '#eab308',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'vault',
      isQuickSend: false,
    },
    {
      id: 'c-link-favicon',
      kind: 'link',
      linkArtwork: 'favicon',
      title: 'linear.app',
      subtitle: 'The Linear Method: practices for building software that feels effortless',
      customTitle: '',
      linkUrl: 'https://linear.app/method',
      linkDescription: 'How opinionated defaults, instant feedback, and small details compound into beloved tools.',
      thumbnail: ART.faviconLinear,
      relativeTime: '22 min ago',
      sourceName: 'Edge',
      sourceMonogram: 'Ed',
      sourceBadgeColor: '#1d76db',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'inspirations',
      isQuickSend: false,
    },
    {
      id: 'c-link-plain',
      kind: 'link',
      linkArtwork: 'globe',
      title: 'docs.rs',
      subtitle: 'slint / latest / slint / struct.Timer.html',
      customTitle: '',
      linkUrl: 'https://docs.rs/slint/latest/slint/struct.Timer.html',
      linkDescription: '',
      relativeTime: '30 min ago',
      sourceName: 'Firefox',
      sourceMonogram: 'Fx',
      sourceBadgeColor: '#e66000',
      sourceGlyph: '',
      favorite: false,
      categoryId: '',
      isQuickSend: false,
    },
    {
      id: 'c-link-bare',
      kind: 'link',
      linkArtwork: 'globe',
      title: 'example.com',
      subtitle: '',
      customTitle: '',
      linkUrl: 'https://example.com/',
      linkDescription: '',
      relativeTime: '34 min ago',
      sourceName: 'Clipboard',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'clipboard',
      favorite: false,
      categoryId: '',
      isQuickSend: false,
    },
    {
      id: 'c-text-multiline',
      kind: 'text',
      title: '',
      customTitle: '',
      bodyText: 'Meeting moved to Thursday 3pm, same room. Bring the updated Slint shelf metrics and the light-mode contrast audit notes.',
      hasRich: true,
      richLabel: 'HTML',
      relativeTime: '38 min ago',
      sourceName: 'Outlook',
      sourceMonogram: 'Ol',
      sourceBadgeColor: '#0078d4',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'prompts',
      isQuickSend: false,
    },
    {
      id: 'c-json-text',
      kind: 'text',
      title: '',
      customTitle: '',
      bodyText: '{"theme":"dark","edge":"top","floating":false,"cardSize":2,"textScale":0,"textWeight":0}',
      isCode: true,
      relativeTime: '41 min ago',
      sourceName: 'Clipboard',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'clipboard',
      favorite: false,
      categoryId: 'grain',
      isQuickSend: false,
    },
    {
      id: 'c-color-lilac',
      kind: 'color',
      title: '#C19AFA',
      customTitle: '',
      subtitle: 'rgb(193, 154, 250)',
      swatchColor: '#C19AFA',
      swatchDarkText: true,
      relativeTime: '45 min ago',
      sourceName: 'Clipboard',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'clipboard',
      favorite: false,
      categoryId: 'colors',
      isQuickSend: false,
    },
    {
      id: 'c-color-renamed',
      kind: 'color',
      title: '#F5B100',
      customTitle: 'Paste Stack Amber',
      subtitle: 'rgb(245, 177, 0)',
      swatchColor: '#F5B100',
      swatchDarkText: true,
      relativeTime: '50 min ago',
      sourceName: 'Figma',
      sourceMonogram: 'Fg',
      sourceBadgeColor: '#a259ff',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'colors',
      isQuickSend: false,
    },
    {
      id: 'c-img-ui',
      kind: 'image',
      title: 'clip-2026-12-09-1014.png',
      customTitle: '',
      thumbnail: ART.uiShot,
      dimsText: '1920 × 1260',
      sizeText: '512 KB',
      relativeTime: '54 min ago',
      sourceName: 'Snipping Tool',
      sourceMonogram: 'Sn',
      sourceBadgeColor: '#e53935',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'assets',
      isQuickSend: false,
    },
    {
      id: 'c-file-pdf',
      kind: 'file',
      title: 'Boarding pass — SFO to NRT.pdf',
      customTitle: '',
      fileExt: 'PDF',
      fileFamily: 'pdf',
      sizeText: '174 KB',
      relativeTime: '1h ago',
      sourceName: 'Explorer',
      sourceMonogram: 'Ex',
      sourceBadgeColor: '#d99a00',
      sourceGlyph: '',
      favorite: false,
      categoryId: '',
      isQuickSend: false,
    },
    {
      id: 'c-file-audio',
      kind: 'file',
      title: 'podcast-intro-master-v3.mp3',
      customTitle: '',
      fileExt: 'MP3',
      fileFamily: 'audio',
      sizeText: '4.2 MB',
      relativeTime: '1h ago',
      sourceName: 'Explorer',
      sourceMonogram: 'Ex',
      sourceBadgeColor: '#d99a00',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'assets',
      isQuickSend: false,
    },
    {
      id: 'c-file-unknown',
      kind: 'file',
      title: 'scene-final.blend',
      customTitle: '',
      fileExt: 'BLEND',
      fileFamily: '',
      sizeText: '61.0 MB',
      relativeTime: '2h ago',
      sourceName: 'Explorer',
      sourceMonogram: 'Ex',
      sourceBadgeColor: '#d99a00',
      sourceGlyph: '',
      favorite: false,
      categoryId: '',
      isQuickSend: false,
    },
    {
      id: 'c-svg-code',
      kind: 'text',
      title: 'trend-up.svg',
      customTitle: '',
      bodyText: ART.svgSample,
      isSvg: true,
      isCode: true,
      relativeTime: '2h ago',
      sourceName: 'Figma',
      sourceMonogram: 'Fg',
      sourceBadgeColor: '#a259ff',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'assets',
      isQuickSend: false,
    },
    {
      id: 'c-link-purple',
      kind: 'link',
      linkArtwork: 'preview',
      title: 'raycast.com',
      subtitle: 'Pricing & Pro Sync Overview',
      customTitle: '',
      linkUrl: 'https://raycast.com/pricing',
      linkDescription: 'Compare free local tools with team extensions and custom themes.',
      thumbnail: ART.linkOgPurple,
      relativeTime: '3h ago',
      sourceName: 'Edge',
      sourceMonogram: 'Ed',
      sourceBadgeColor: '#1d76db',
      sourceGlyph: '',
      favorite: false,
      categoryId: 'inspirations',
      isQuickSend: false,
    },
    // Quick Send lane items
    {
      id: 'qs-photo',
      kind: 'image',
      title: 'IMG_4821_golden_hour.jpg',
      customTitle: '',
      thumbnail: ART.portraitArch,
      dimsText: '1520 × 2160',
      sizeText: '1.8 MB',
      relativeTime: '2m ago',
      ttlText: '23h left',
      ttlUrgent: false,
      sourceName: 'Pixel 8',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'phone',
      favorite: false,
      categoryId: '',
      isQuickSend: true,
      canSave: true,
      showSaveButton: true,
      saveState: '',
      hasLibraryCopy: false,
    },
    {
      id: 'qs-doc-urgent',
      kind: 'file',
      title: 'Signed_NDA_2026.docx',
      customTitle: '',
      fileExt: 'DOCX',
      fileFamily: 'doc',
      sizeText: '145 KB',
      relativeTime: '11h ago',
      ttlText: '38m left',
      ttlUrgent: true,
      sourceName: 'Pixel 8',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'phone',
      favorite: false,
      categoryId: '',
      isQuickSend: true,
      canSave: true,
      showSaveButton: true,
      saveState: 'saved',
      hasLibraryCopy: true,
    },
    {
      id: 'qs-note',
      kind: 'text',
      title: '',
      customTitle: '',
      bodyText: 'Gate code is 4819#. Park in visitor bay B2 near the south elevator.',
      relativeTime: '14m ago',
      ttlText: '23h left',
      ttlUrgent: false,
      sourceName: 'Pixel 8',
      sourceMonogram: '',
      sourceBadgeColor: '#3a3a42',
      sourceGlyph: 'phone',
      favorite: false,
      categoryId: '',
      isQuickSend: true,
      canSave: false,
      showSaveButton: false,
      saveState: '',
      hasLibraryCopy: false,
    },
  ];

  // Exact Slint 1:1 Default Design Tokens (every tweakable visual property)
  const SLINT_DEFAULTS = {
    // Layout & Shell
    edge: 'top',            // top | bottom | left | right
    floating: false,
    edgeGap: 16,
    shelfTier: 2,           // 0 XS, 1 S, 2 M, 3 L, 4 XL
    cardSizePreset: 2,      // 0 Small, 1 Medium, 2 Default, 3 Large
    theme: 'dark',          // dark | light
    mode: 'normal',         // normal | drag | stack
    animDuration: 220,
    showTaskbar: true,
    wallpaperDim: 0,
    wallpaperBlur: 0,
    showWallpaper: true,

    // Panel Surface
    panelBg: '#000000',
    panelBgAlpha: 100,      // % (0..100)
    panelBlur: 0,           // px (backdrop-filter blur for glass experiments)
    panelBorderColor: '#ffffff',
    panelBorderAlpha: 13,   // % (floating border ~0x22 = 13%)
    panelBorderWidth: 0,    // 0px docked (notch.slint), 1px when floating
    panelRadius: 24,        // docked 24px, floating 20px
    panelFlare: 16,         // px
    panelPad: 12,           // px
    panelShadowBlur: 0,     // px (9 in floating, 10 in light docked)
    panelShadowAlpha: 47,   // %

    // Card Geometry & Surface
    cardWidth: 188,
    cardHeight: 132,
    cardGap: 12,
    cardRadius: 14,
    cardPad: 12,
    cardBg: '#1a1a1c',
    cardBgAlpha: 100,
    cardHoverBg: '#212124',
    cardHoverBgAlpha: 100,
    cardBorderColor: '#ffffff',
    cardBorderAlpha: 5,     // #ffffff0d ≈ 5%
    cardHoverBorderAlpha: 11, // #ffffff1c ≈ 11%
    cardBorderWidth: 1,
    cardShadowBlur: 0,
    cardShadowAlpha: 0,
    cardFocusColor: '#0a84ff',
    cardFocusWidth: 2,

    // Typography
    fontSans: '"Segoe UI", system-ui, -apple-system, sans-serif',
    fontMono: '"Consolas", "Cascadia Mono", ui-monospace, monospace',
    bodySize: 12,
    bodyLine: 16,
    bodyWeight: 400,
    titleWeight: 600,
    bodyColor: '#f2f2f7',
    bodyOpacity: 100,       // %
    letterSpacing: 0,       // px
    textMaxLines: 3,
    titleMaxLines: 2,
    labelSize: 10,
    metaSize: 10,
    metaColor: '#ebebf5',
    metaOpacity: 52,        // #ebebf585 ≈ 52%
    linkInk: '#83a5cc',
    hintSize: 9,

    // Icons, Buttons, Pills & Search
    footerH: 16,
    contentFooterGap: 8,
    sourceIconSize: 14,
    sourceIconRadiusRatio: 28, // % of icon size
    actionBtnSize: 30,
    actionIconSize: 18,
    hoverScrimAlpha: 72,    // #000000b8 ≈ 72%
    starOnColor: '#f2c14e',
    tabHeight: 28,
    tabRadius: 14,
    tabPadX: 12,
    tabGap: 5,
    tabFontSize: 11,
    tabFontWeight: 600,
    tabCountSize: 9.5,
    tabBg: '#1f1f1f',
    tabActiveBg: '#ffffff',
    tabActiveFg: '#000000',
    searchHeight: 26,
    searchFontSize: 12.5,

    // Media, Links, Files, Colors, Secrets
    imageFit: 'cover',      // cover | contain
    imageInset: 0,          // px padding around card image
    imageInnerRadius: 0,    // px when inset > 0
    photoScrimOpacity: 100, // %
    linkScrimOpacity: 100,  // %
    playBadgeSize: 28,
    playBadgeAlpha: 50,
    fileGlyphSize: 80,
    fileGlyphAlpha: 38,
    fileGlowAlpha: 20,
    colorHexDelta: 1,       // +1px over bodySize
    colorShowRgb: true,     // adapter.rs line 721 ALWAYS populates subtitle = rgb(r, g, b)
    showTextTypeLabel: false,
    secretDotsSpacing: 1.5,

    // Preview Panel
    previewGap: 8,
    previewRadius: 18,
    previewPad: 12,
    previewMediaRadius: 10,
    previewBodySize: 12,
    previewMaxHeight: 540,

    // Experimentation Helpers
    showPickHints: false,
    forceHoverCard: false,
    showCardSendZone: false,
  };

  // Theme-specific color defaults so switching Dark <-> Light updates surface/ink colors cleanly
  const THEME_PALETTES = {
    dark: {
      panelBg: '#000000',
      panelBorderColor: '#ffffff',
      panelBorderAlpha: 13,
      panelShadowBlur: 0,
      panelShadowAlpha: 47,
      cardBg: '#1a1a1c',
      cardHoverBg: '#212124',
      cardBorderColor: '#ffffff',
      cardBorderAlpha: 5,
      cardHoverBorderAlpha: 11,
      cardFocusColor: '#0a84ff',
      bodyColor: '#f2f2f7',
      metaColor: '#ebebf5',
      metaOpacity: 52,
      linkInk: '#83a5cc',
      starOnColor: '#f2c14e',
      tabBg: '#1f1f1f',
      tabActiveBg: '#ffffff',
      tabActiveFg: '#000000',
    },
    light: {
      panelBg: '#f2f2f6',
      panelBorderColor: '#000000',
      panelBorderAlpha: 12,
      panelShadowBlur: 10,
      panelShadowAlpha: 14,
      cardBg: '#ffffff',
      cardHoverBg: '#f9f9fc',
      cardBorderColor: '#000000',
      cardBorderAlpha: 8,
      cardHoverBorderAlpha: 18,
      cardFocusColor: '#0066dc',
      bodyColor: '#141418',
      metaColor: '#5a5a66',
      metaOpacity: 100,
      linkInk: '#386291',
      starOnColor: '#c88a04',
      tabBg: '#e2e2e8',
      tabActiveBg: '#18181c',
      tabActiveFg: '#ffffff',
    },
  };

  window.ShelfData = {
    ART,
    CATEGORY_COLORS_MUTED,
    CATEGORY_COLORS_TONAL,
    CARD_SIZE_PRESETS,
    SHELF_TIERS,
    FILE_COLORS,
    INITIAL_CATEGORIES,
    INITIAL_DEVICES,
    INITIAL_ITEMS,
    SLINT_DEFAULTS,
    THEME_PALETTES,
    parseHex,
    toHex,
    brightenHex,
    prefersDarkText,
    colorFormats,
    resolveCategoryPillColors,
    swatchName,
  };
})();
