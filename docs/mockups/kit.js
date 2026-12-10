/* mdfile mockups 2026-12-10: shared icons, sample data and window builders. Plain JS, no build step.
   Chrome glyphs are the toolkit's own path data (markdown-shared-rs mdshared-ui/src/glyph.rs:
   16-unit grid, 1.25 stroke, round ends, never filled). Glyphs marked NEW are not in the toolkit yet. */
const PAGES = [
 // file, title, what it shows, the decision it informs
 ['00-look-compare','Look A against look B','The same folder in the mdview-family look (top) and the Windows 11 / Fluent-like look (bottom), fixed side by side.','Decided: look A is the default. Look B stays here as the possible theme option (PLAN section 4a).'],
 ['01-icons-compare','Drawn icons against system icons','The same list with the own drawn set (top, the default) and with system-style shell icons (bottom, the possible option).','Decided: drawn icons are the default; programs, shortcuts and .ico files show their own icon either way.'],
 ['02-first-run','First run: Home','The very first window: pinned folders, drives with free space, nothing to set up.','Whether the first screen is familiar enough (a cleaner Explorer), and Home against "open Documents".'],
 ['03-details','Details list with the sidebar','The everyday view: places, drives, the folder tree open and synced, three files selected.','Row height, column set, sidebar sections and what collapses.'],
 ['04-grid','Grid view','A photo folder as thumbnails, with a pending and a failed thumbnail, and the View menu with the three views.','Grid cell size and how thumbnails arrive.'],
 ['06-tree-in-list','Tree view','The third view mode: the folder as an indented tree with the same columns, three folders open, one still loading.','Indent, chevrons and how a slow child folder looks.'],
 ['07-tabs','Tabs','Several tabs (a search tab, a split tab, a hovered tab), and below it the crowded state with the overflow menu.','Tab shape, what a split or search tab says, overflow.'],
 ['08-split','Split on demand: before and after','One pane with the Split button (top); the same tab split, with the two "to other pane" buttons (bottom).','Whether split feels like a state you enter and leave, not a second program.'],
 ['09-address','Address bar while typing','Folder completion on a typed path (top) and shell: names (bottom).','Completion behaviour, and what happens with text that is not a path.'],
 ['10-search-here','Search: filter this folder','Typing filters the current folder at once; the scope and filter chips appear with the focus.','The default scope (this folder first, one click to everywhere).'],
 ['11-search-everywhere','Search: whole drives, with query filters','Index results across drives with the Folder column and chips that mirror the typed query (top); the offer when the optional search service is not installed (bottom).','Results layout, the query language surface, and the wording of the offer.'],
 ['12-palette','Command palette','Commands filtered by a few letters, with keys and a reason on a disabled row.','Whether the palette is enough to keep the bar this small.'],
 ['13-context-menu','The context menu','The chosen design: one menu drawn by mdfile with the shell entries merged in, shown loaded and while loading (top); the raw Windows popup, kept as the fallback (bottom).','Decided: the merged menu. The native popup is the fallback only.'],
 ['14-queue','File-operation queue','The Operations panel: one job running, one paused, one waiting (reorder), two done with Undo.','Queue layout and controls; the pill in the status bar.'],
 ['15-conflict','Smart conflict dialog','Asked once before the copy: whole-job answers (top) and the per-file table with both files side by side (bottom).','Default answer, what "same" may claim, how much to show.'],
 ['16-undo','Undo: toast and history','The toast after a move, a toast with failures, and the history list in the Operations panel.','Toast timing and what the history promises.'],
 ['17-offline-share','An offline network share that does not hang','The 2-second "connecting" state (top) and the error page after a timeout with the rest of the window live (bottom).','The load stages and their wording.'],
 ['18-settings','Settings','One small page per topic, the default-file-manager switch, advanced folded away.','How little Settings can be.'],
 ['19-disclosure','Progressive disclosure','The window at rest (top), and everything that can appear with what summons it, numbered (bottom).','What is hidden at first and how it appears.'],
];

const G = {
 back:'M13 8H3M7 4L3 8l4 4', fwd:'M3 8h10M9 4l4 4-4 4', up:'M8 13V3M4 7l4-4 4 4' /*NEW*/, reload:'M11.9 4.1A5.5 5.5 0 1 0 13.5 8M12.5 1.5v3h-3',
 search:'M2.5 7a4.5 4.5 0 1 0 9 0a4.5 4.5 0 1 0-9 0zM10.3 10.3L14 14', close:'M3.5 3.5l9 9M12.5 3.5l-9 9', plus:'M3 8h10M8 3v10',
 more:'M3.075 8a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM7.575 8a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM12.075 8a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0z',
 cup:'M3.5 10.2L8 5.7l4.5 4.5', cdown:'M3.5 5.8L8 10.3l4.5-4.5', cright:'M5.8 3.5L10.3 8l-4.5 4.5',
 folder:'M1.5 4a1 1 0 0 1 1-1h3.2l1.5 1.5h6.3a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z',
 doc:'M4 1.5h5L12.5 5v9a.5 .5 0 0 1-.5 .5H4a.5 .5 0 0 1-.5-.5V2a.5 .5 0 0 1 .5-.5zM9 1.5V5h3.5',
 newfile:'M8 14.5H4a.5 .5 0 0 1-.5-.5V2a.5 .5 0 0 1 .5-.5h5L12.5 5v3M9 1.5V5h3.5M12 10.5v4M10 12.5h4',
 copy:'M6 5.5h7.5a.5 .5 0 0 1 .5 .5v8a.5 .5 0 0 1-.5 .5H6a.5 .5 0 0 1-.5-.5V6a.5 .5 0 0 1 .5-.5zM3.5 10.5H2.5a.5 .5 0 0 1-.5-.5V2a.5 .5 0 0 1 .5-.5H10a.5 .5 0 0 1 .5 .5v1.5',
 cut:'M2.5 12a1.9 1.9 0 1 0 3.8 0a1.9 1.9 0 1 0-3.8 0zM9.7 12a1.9 1.9 0 1 0 3.8 0a1.9 1.9 0 1 0-3.8 0zM5.5 10.4L12 1.8M10.5 10.4L4 1.8',
 paste:'M5.5 3H4a.5 .5 0 0 0-.5 .5V14a.5 .5 0 0 0 .5 .5h8a.5 .5 0 0 0 .5-.5V3.5A.5 .5 0 0 0 12 3h-1.5M6 1.5h4a.5 .5 0 0 1 .5 .5v2.5h-5V2a.5 .5 0 0 1 .5-.5zM6 8.2h4M6 11h4',
 del:'M2.5 4h11M6 4V2.5a.5 .5 0 0 1 .5-.5h3a.5 .5 0 0 1 .5 .5V4M4 4l.6 9.4a.6 .6 0 0 0 .6 .6h5.6a.6 .6 0 0 0 .6-.6L12 4M6.7 6.6v4.8M9.3 6.6v4.8',
 rename:'M2.5 13.5l.7-3 7.5-7.5a1.3 1.3 0 0 1 1.8 0l.5 .5a1.3 1.3 0 0 1 0 1.8L5.5 12.8zM9.7 4l2.3 2.3',
 view:'M2 3h12a.5 .5 0 0 1 .5 .5v9a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5v-9A.5 .5 0 0 1 2 3zM1.5 6.5h13M6 3v10',
 split:'M2 2.5h12a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM8 2.5v11',
 toother:'M2 2.5h12a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM8 2.5v11M10 8h3M11.8 6.8L13 8l-1.2 1.2',
 sidebar:'M2 2.5h12a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM5.5 2.5v11',
 gear:'M5.8 8a2.2 2.2 0 1 0 4.4 0a2.2 2.2 0 1 0-4.4 0zM8 1.5v2M8 12.5v2M1.5 8h2M12.5 8h2M3.4 3.4l1.4 1.4M11.2 11.2l1.4 1.4M3.4 12.6l1.4-1.4M11.2 4.8l1.4-1.4',
 pin:'M5.5 2.5h5M6.5 2.5v3.5L4.5 9.5h7L9.5 6V2.5M8 9.5v4', undo:'M3 6.5h6.5a3.5 3.5 0 0 1 0 7H6M5.5 4L3 6.5 5.5 9',
 pause:'M5.5 3.5v9M10.5 3.5v9', play:'M4.5 3l8.5 5-8.5 5z', clock:'M2 8a6 6 0 1 0 12 0a6 6 0 1 0-12 0zM8 4.6V8l2.3 1.4',
 info:'M2 8a6 6 0 1 0 12 0a6 6 0 1 0-12 0zM8 7.3v3.9M7.825 4.9a.175 .175 0 1 0 .35 0a.175 .175 0 1 0-.35 0z',
 warn:'M8 2.2l6.2 10.9a.6 .6 0 0 1-.5 .9H2.3a.6 .6 0 0 1-.5-.9zM8 6.4v3.4M7.825 11.7a.175 .175 0 1 0 .35 0a.175 .175 0 1 0-.35 0z',
 check:'M3 8.5l3.2 3.2L13 5', globe:'M2 8a6 6 0 1 0 12 0a6 6 0 1 0-12 0zM2 8h12M8 2C6 3.6 5 5.6 5 8s1 4.4 3 6c2-1.6 3-3.6 3-6s-1-4.4-3-6z',
 download:'M8 2v8.5M4.5 7L8 10.5 11.5 7M2.5 13.5h11', drive:'M2.5 9.5h11v3.5h-11zM2.5 9.5l1.8-6h7.4l1.8 6M11 11.3h.6',
 image:'M2.5 2.5h11a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1zM1.8 11.6l3.4-3.4 2.9 2.9 2-2 4.1 4.1M9.5 5.7a1.1 1.1 0 1 0 2.2 0a1.1 1.1 0 1 0-2.2 0z',
 music:'M6 12V3.5l7-1.5V10.5M6 12a2 2 0 1 1-4 0a2 2 0 1 1 4 0zM13 10.5a2 2 0 1 1-4 0a2 2 0 1 1 4 0z',
 video:'M2.5 3.5h11a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1zM6.7 5.9l3.6 2.1-3.6 2.1z',
 desktop:'M2 2.5h12a.5 .5 0 0 1 .5 .5v7.5a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM5.5 14h5M8 11v3',
 recent:'M4.1 4.1A5.5 5.5 0 1 1 2.5 8M3.5 1.5v3h3M8 5v3.3l2.2 1.3', sort:'M4 3v10M2 11l2 2 2-2M8.5 4h3M8.5 8h4.5M8.5 12h6',
 filter:'M2.5 3h11L9.5 8v5l-3-1.5V8z', keyboard:'M2.5 4h11a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM4.2 6.8h1M7.5 6.8h1M10.8 6.8h1M5 9.6h6',
 openwith:'M7 3H3.5a.5 .5 0 0 0-.5 .5v9a.5 .5 0 0 0 .5 .5h9a.5 .5 0 0 0 .5-.5V9M9.6 2.5h3.9v3.9M13.5 2.5l-6 6',
 shield:'M8 1.8l5.2 1.9v4c0 3.2-2.2 5.5-5.2 6.6-3-1.1-5.2-3.4-5.2-6.6v-4z', link:'M8.6 4.3l.9-.9a2.5 2.5 0 0 1 3.5 3.5l-1.9 1.9a2.5 2.5 0 0 1-3.5 0M7.4 11.7l-.9 .9a2.5 2.5 0 0 1-3.5-3.5l1.9-1.9a2.5 2.5 0 0 1 3.5 0',
 min:'M3 8.5h10', max:'M4 3h8a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z', wclose:'M3 3l10 10M13 3L3 13',
 home:'M2.5 7.5L8 2.5l5.5 5v6H10v-4H6v4H2.5z' /*NEW*/, usb:'M5.5 6h5v8h-5zM6.5 6V2.5h3V6' /*NEW*/, newfolder:'M1.5 4a1 1 0 0 1 1-1h3.2l1.5 1.5h6.3a1 1 0 0 1 1 1V8M8 13H2.500a1 1 0 0 1-1-1V4M12 10.500v4M10 12.500h4' /*NEW*/,
 grid:'M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z' /*NEW*/, list:'M5.5 4h8M5.5 8h8M5.5 12h8M2.275 4a.325 .325 0 1 0 .65 0a.325 .325 0 1 0-.65 0zM2.275 8a.325 .325 0 1 0 .65 0a.325 .325 0 1 0-.65 0zM2.275 12a.325 .325 0 1 0 .65 0a.325 .325 0 1 0-.65 0z',
 tree:'M2.5 3.5h6M5.5 8h8M5.5 12.5h8M3.5 3.5v9h2M3.5 8h2' /*NEW*/, grip:'M6 4v.01M10 4v.01M6 8v.01M10 8v.01M6 12v.01M10 12v.01' /*NEW*/, term:'M2 3h12a.5 .5 0 0 1 .5 .5v9a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5v-9A.5 .5 0 0 1 2 3zM4.500 6.500L6.500 8.500 4.500 10.500M8 10.500h3.500' /*NEW*/,
};
const g=(n,s=16,st='')=>`<svg class="g" width="${s}" height="${s}" viewBox="0 0 16 16" style="${st}"><path d="${G[n]}"/></svg>`;

/* ---- file icons: every icon is drawn twice (system-style and own); CSS shows one ---- */
const LN=(d,c='currentColor',w=1.2)=>`<path d="${d}" fill="none" stroke="${c}" stroke-width="${w}" stroke-linecap="round" stroke-linejoin="round"/>`;
const SP='<path d="M3.5 1.500h6l3 3v10h-9z" fill="#fff" stroke="#8f959e" stroke-width=".7" stroke-linejoin="round"/><path d="M9.500 1.500v3h3z" fill="#dfe3e8" stroke="#8f959e" stroke-width=".7" stroke-linejoin="round"/>';
const TILE=(c,ch,fs=5.8)=>`<rect x="1" y="7" width="8.600" height="7" rx="1.400" fill="${c}"/><text x="5.300" y="${fs<5?12.2:12.7}" font-size="${fs}" font-weight="700" text-anchor="middle" fill="#fff" font-family="Segoe UI,Arial,sans-serif">${ch}</text>`;
const SFOLD='<path d="M1 4.200c0-.7.5-1.200 1.200-1.200h3.300c.4 0 .7.100 1 .400l1 .900h6.300c.7 0 1.200.5 1.200 1.200V7H1z" fill="#e39a12"/><path d="M1 5.900c0-.3.300-.6.600-.6h12.800c.3 0 .6.300.6.6v6.400c0 .7-.5 1.200-1.200 1.200H2.200c-.7 0-1.200-.5-1.200-1.200z" fill="#ffd257"/>';
const SIMG='<rect x="1.500" y="2.500" width="13" height="11" rx="1.200" fill="#fff" stroke="#8a8f98" stroke-width=".7"/><rect x="2.700" y="3.700" width="10.600" height="8.600" fill="#8fd0ff"/><path d="M2.700 12.300l3.200-4 2.500 2.600 1.800-1.700 3.100 3.100z" fill="#3a9a5c"/><circle cx="10.600" cy="6" r="1.100" fill="#ffd54a"/>';
const SDRV='<rect x="1" y="6.500" width="14" height="6" rx="1.200" fill="#cfd4dc" stroke="#858c97" stroke-width=".6"/><rect x="2.600" y="10" width="3" height="1" rx=".5" fill="#2f7fd8"/>';
const APP='<rect x="1.500" y="1.500" width="13" height="13" rx="3" fill="#2b5fab"/><path d="M4 6.200a.8.8 0 0 1 .8-.8h2l1 1h3.400a.8.8 0 0 1 .8.8v3.600a.8.8 0 0 1-.8.8H4.800a.8.8 0 0 1-.8-.8z" fill="#fff"/>';
const SARROW='<rect x=".5" y="9.500" width="6" height="6" rx="1" fill="#fff" stroke="#8f959e" stroke-width=".6"/><path d="M2 14c0-2 1-3 2.600-3M3.700 9.900l1.200 1.100-1.200 1.100" stroke="#1a6fd4" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>';
const SYS={
 folder:SFOLD, blank:SP, doc:SP+TILE('#185abd','W'), sheet:SP+TILE('#107c41','X'), slide:SP+TILE('#c43e1c','P'), pdf:SP+TILE('#d93025','PDF',3.7),
 text:SP+LN('M5.500 7h5M5.500 9h5M5.500 11h3.500','#8f959e',.9), code:SP+LN('M6.600 8L4.900 9.800l1.700 1.800M9.400 8l1.700 1.800-1.700 1.800','#1f8ad6',1.2),
 md:'<rect x="1.500" y="2.500" width="13" height="11" rx="2.400" fill="#2b5fab"/>'+LN('M3.800 10.500V5.800l1.900 2.300 1.900-2.300v4.700M11 5.800v4.400M9.500 8.900l1.500 1.600 1.500-1.600','#fff',1.2),
 image:SIMG, video:'<rect x="1.500" y="2.500" width="13" height="11" rx="1.600" fill="#3b3f4a"/><path d="M6.500 5.600l4 2.400-4 2.400z" fill="#fff"/><path d="M3 4v8M13 4v8" stroke="#8a8f98" stroke-width=".8" stroke-dasharray="1 1"/>',
 audio:'<circle cx="8" cy="8" r="6.500" fill="#e8663d"/>'+LN('M7 10.500V5.500l3.500-.8v4.800','#fff',1.1)+'<circle cx="6" cy="10.500" r="1.200" fill="#fff"/><circle cx="9.500" cy="9.500" r="1.200" fill="#fff"/>',
 zip:SFOLD+'<path d="M8 3.500v9" stroke="#7a5a12" stroke-width="1.600" stroke-dasharray="1.200 1"/>',
 exe:'<rect x="1.500" y="3" width="13" height="10" rx="1" fill="#fff" stroke="#6b7684" stroke-width=".7"/><rect x="1.500" y="3" width="13" height="3" rx="1" fill="#2f7fd8"/>',
 lnk:APP+SARROW, app:APP,
 home:'<path d="M1.800 8.200L8 2.300l6.200 5.900v5.300a.5.5 0 0 1-.5.5H2.300a.5.5 0 0 1-.5-.5z" fill="#f2a33a"/><rect x="6.400" y="9.300" width="3.200" height="4.700" rx=".4" fill="#fff"/>',
 desktop:'<rect x="1.500" y="2.500" width="13" height="9" rx="1.300" fill="#3a96dd"/><rect x="7.300" y="11.500" width="1.400" height="1.700" fill="#7a8794"/><rect x="5" y="13" width="6" height="1.200" rx=".6" fill="#7a8794"/>',
 downloads:'<rect x="2" y="2" width="12" height="12" rx="2.600" fill="#2aa55d"/>'+LN('M8 4.600v5.400M5.600 7.900L8 10.300l2.400-2.400M5 12h6','#fff',1.3),
 documents:SP+LN('M5.500 7h5M5.500 9h5M5.500 11h3.500','#4a8fd9',1), pictures:SIMG,
 music:'<rect x="2" y="2" width="12" height="12" rx="2.600" fill="#e8663d"/>'+LN('M7 10.800V5.600l3.400-.8v4.900','#fff',1.1)+'<circle cx="6" cy="10.800" r="1.100" fill="#fff"/><circle cx="9.400" cy="9.700" r="1.100" fill="#fff"/>',
 videos:'<rect x="2" y="2" width="12" height="12" rx="2.600" fill="#8a5cd6"/><path d="M6.600 5.400l4.200 2.600-4.200 2.600z" fill="#fff"/>',
 drive:SDRV, cdrive:SDRV+'<path d="M5.900 1h2v2h-2zM8.200 1h2v2h-2zM5.900 3.300h2v2h-2zM8.200 3.300h2v2h-2z" fill="#2f7fd8"/>',
 usb:'<rect x="4.500" y="5.500" width="7" height="9" rx="1.200" fill="#cfd4dc" stroke="#858c97" stroke-width=".6"/><rect x="6" y="2" width="4" height="3.500" fill="#eef0f3" stroke="#858c97" stroke-width=".6"/>',
 net:'<rect x="1" y="3.500" width="14" height="6" rx="1.200" fill="#cfd4dc" stroke="#858c97" stroke-width=".6"/><rect x="2.600" y="7" width="3" height="1" rx=".5" fill="#2aa55d"/><path d="M8 9.500v2.500M2.500 12.800h11" stroke="#2aa55d" stroke-width="1.500"/>',
 pc:'<rect x="1.500" y="2.500" width="13" height="9" rx="1.300" fill="#5aa7e6"/><rect x="2.700" y="3.700" width="10.600" height="6.600" fill="#cfe8fb"/><rect x="5" y="13" width="6" height="1.200" rx=".6" fill="#7a8794"/><rect x="7.300" y="11.500" width="1.400" height="1.700" fill="#7a8794"/>',
};
const OP=LN(G.doc,'currentColor',1.1);
const OWN={
 folder:`<path d="${G.folder}" fill="var(--folder)"/>`, blank:OP,
 doc:OP+LN('M5.600 8h4.800M5.600 10h4.800M5.600 12h3','var(--k-doc)',1.1), sheet:OP+LN('M5.500 7.800h5v4.400h-5zM5.500 10h5M8 7.800v4.400','var(--k-sheet)',.9),
 slide:OP+'<rect x="5.300" y="8" width="5.400" height="3.800" rx=".7" fill="var(--k-slide)"/>', pdf:OP+'<rect x="5.300" y="9" width="5.400" height="3" rx=".7" fill="var(--k-pdf)"/>',
 text:OP+LN('M5.600 8h4.800M5.600 10h4.800M5.600 12h3','var(--k-text)',1.1), code:OP+LN('M7 8.200L5.400 10 7 11.800M9 8.200l1.600 1.800L9 11.800','var(--k-code)',1.2),
 md:OP+LN('M5.300 12V8.300l1.300 1.500 1.300-1.500V12M10.300 8.300v3.300M9.300 10.700l1 1 1-1','var(--k-doc)',1),
 image:OP+'<path d="M5 12.300l2-2.700 1.400 1.500 1-1 1.600 2.200z" fill="var(--k-img)"/><circle cx="9.900" cy="7.900" r=".8" fill="var(--k-img)"/>',
 video:OP+'<path d="M6.300 7.600l4.200 2.400-4.200 2.400z" fill="var(--k-vid)"/>', audio:OP+'<circle cx="7" cy="11.200" r="1.400" fill="var(--k-aud)"/>'+LN('M8.400 11.200V7.400l2.100-.5','var(--k-aud)',1.1),
 zip:OP+LN('M8 6.500v1M8 8.500v1M8 10.500v1.500','var(--k-zip)',1.6), exe:OP+'<rect x="5.300" y="8" width="5.400" height="4" rx=".6" fill="none" stroke="var(--k-exe)" stroke-width="1"/><rect x="5.300" y="8" width="5.400" height="1.400" fill="var(--k-exe)"/>',
 lnk:OP+LN('M5.500 12.300c0-2 1.200-3.300 3.200-3.300M7.500 7.500L9 9l-1.500 1.500','var(--accent)',1.2), app:OP+'<rect x="5.300" y="8" width="5.400" height="4" rx=".6" fill="var(--k-exe)"/>',
 home:LN(G.home,'currentColor',1.25), desktop:LN(G.desktop,'currentColor',1.25), downloads:LN(G.download,'currentColor',1.25), documents:LN(G.doc,'currentColor',1.25),
 pictures:LN(G.image,'currentColor',1.25), music:LN(G.music,'currentColor',1.25), videos:LN(G.video,'currentColor',1.25), drive:LN(G.drive,'currentColor',1.25), cdrive:LN(G.drive,'currentColor',1.25),
 usb:LN(G.usb,'currentColor',1.25), net:LN(G.globe,'currentColor',1.25), pc:LN(G.desktop,'currentColor',1.25),
};
OWN.lnk=SYS.lnk;OWN.app=SYS.app;OWN.exe=SYS.exe;SYS.setup='<rect x="1.500" y="1.500" width="13" height="13" rx="3" fill="#2b5fab"/>'+LN('M4 10.500V5.800l1.900 2.300 1.900-2.300v4.700M11 5.800v4.400M9.500 8.900l1.500 1.600 1.500-1.600','#fff',1.2);OWN.setup=SYS.setup;
const fi=(k,s=16)=>`<span class="fi" style="width:${s}px;height:${s}px"><svg class="i-sys" viewBox="0 0 16 16">${SYS[k]||SYS.blank}</svg><svg class="i-own" viewBox="0 0 16 16">${OWN[k]||OWN.blank}</svg></span>`;
const thumb=(i,w=96,h=72)=>{const P=[['#8fd0ff','#3a9a5c','#2c6e49','#fff3b0'],['#ffb37a','#7a4b8c','#3b2a5c','#ffe2a8'],['#bfe3ff','#e9eef2','#9fb3c8','#fff'],['#ffd9a0','#c96f3b','#7a3f1d','#fff1c9'],['#9ad1c6','#2f7a78','#1d4f55','#f4ffd9'],['#d7c7ff','#5b6fd6','#2c3a8c','#fff']][i%6];const sx=18+(i*23)%60;
 return `<svg class="th" width="${w}" height="${h}" viewBox="0 0 96 72" preserveAspectRatio="xMidYMid slice"><rect width="96" height="72" fill="${P[0]}"/><circle cx="${sx}" cy="${16+(i*7)%10}" r="7" fill="${P[3]}"/><path d="M0 72V${46+(i*5)%10}l${18+i%9} -18 18 14 16-10 44 30v8z" fill="${P[1]}"/><path d="M0 72V60l30-12 26 10 40-14v28z" fill="${P[2]}"/></svg>`};

/* ---- sample data ---- */
const F='File folder';
const DEV=[['.git','folder','10.12.2026 19:40',F,''],['.github','folder','02.12.2026 11:05',F,''],['crates','folder','10.12.2026 18:22',F,''],['docs','folder','10.12.2026 19:41',F,''],['ref','folder','10.12.2026 19:20',F,''],['target','folder','10.12.2026 18:25',F,''],['tests','folder','08.12.2026 16:48',F,''],
 ['.gitignore','blank','28.11.2026 09:14','Git Ignore Source File','1 KB'],['AGENTS.md','md','09.12.2026 21:30','Markdown Source File','19 KB'],['build.rs','code','04.12.2026 13:02','Rust Source File','2 KB'],['Cargo.lock','blank','10.12.2026 18:22','LOCK File','151 KB'],['Cargo.toml','code','10.12.2026 18:21','Toml Source File','2 KB'],['CHANGELOG.md','md','10.12.2026 17:55','Markdown Source File','98 KB'],['LICENSE','blank','28.11.2026 09:14','File','2 KB'],['mdfile.ico','app','30.11.2026 22:10','Icon','67 KB'],['mdfile-0.1.0-x64.zip','zip','10.12.2026 18:31','Compressed (zipped) Folder','2,184 KB'],['mdfile.exe - Shortcut.lnk','lnk','10.12.2026 18:33','Shortcut','2 KB'],['README.md','md','10.12.2026 17:02','Markdown Source File','6 KB'],['rust-toolchain.toml','code','28.11.2026 09:14','Toml Source File','1 KB'],['screenshot-details-dark.png','image','10.12.2026 16:44','PNG File','412 KB'],['screenshot-details-light.png','image','10.12.2026 16:43','PNG File','388 KB'],['SECURITY.md','md','28.11.2026 09:14','Markdown Source File','1 KB'],['startup-trace-2026-12-10.csv','sheet','10.12.2026 18:40','Microsoft Excel Comma Separated Values File','14 KB']];
const DOCS=[['Field trip 2026','folder','03.12.2026 08:15',F,''],['Invoices','folder','01.12.2026 10:22',F,''],['Öğrenci listeleri','folder','24.11.2026 14:40',F,''],['Scans','folder','19.10.2026 17:03',F,''],['Taxes 2025','folder','12.03.2026 20:11',F,''],
 ['Annual report 2026.docx','doc','09.12.2026 16:20','Microsoft Word Document','284 KB'],['backup-2026-12-01.zip','zip','01.12.2026 23:58','Compressed (zipped) Folder','1,482,330 KB'],['Budget 2027.xlsx','sheet','08.12.2026 11:47','Microsoft Excel Worksheet','96 KB'],['CV Kaan.docx','doc','14.09.2026 09:30','Microsoft Word Document','41 KB'],['holiday-video.mp4','video','22.08.2026 19:12','MP4 File','418,204 KB'],['IMG_2231.jpg','image','17.10.2026 15:08','JPG File','4,812 KB'],['Kira sözleşmesi – imzalı kopya (son).pdf','pdf','02.11.2026 13:25','PDF Document','1,930 KB'],['Meeting notes.md','md','10.12.2026 09:05','Markdown Source File','7 KB'],['notes.txt','text','05.12.2026 22:41','Text Document','3 KB'],['passport-scan.pdf','pdf','19.10.2026 17:01','PDF Document','2,204 KB'],['Presentation - Q4 review.pptx','slide','07.12.2026 18:02','Microsoft PowerPoint Presentation','12,640 KB'],['Projects - Shortcut.lnk','lnk','28.11.2026 09:20','Shortcut','1 KB'],['report-final.docx','doc','09.12.2026 17:44','Microsoft Word Document','291 KB'],['report-final.pdf','pdf','09.12.2026 17:45','PDF Document','512 KB'],['setup-mdview-1.3.0.exe','setup','30.11.2026 21:15','Application','10,291 KB'],['voice memo 14.m4a','audio','06.12.2026 08:50','M4A File','2,116 KB']];
const PICS=[['Edited','folder'],['RAW','folder'],['IMG_2224.jpg','image'],['IMG_2225.jpg','image'],['IMG_2227.jpg','image'],['IMG_2228.jpg','image'],['IMG_2231.jpg','image'],['IMG_2232.jpg','image'],['IMG_2233.jpg','image'],['IMG_2236.jpg','image'],['IMG_2240.jpg','image'],['IMG_2241.jpg','image'],['balloons-sunrise.png','image'],['Göreme panorama.jpg','image'],['MVI_2245.mp4','video'],['IMG_2246.CR3','image'],['IMG_2247.heic','image'],['itinerary.pdf','pdf'],['notes.md','md'],['map-kapadokya.png','image']];

const K={st:{},g,fi,thumb,DEV,DOCS,PICS};
K.tabs=(tabs)=>tabs.map((t,i)=>{const n=tabs[i+1];const q=!t.on&&!t.hov&&n&&!n.on&&!n.hov;return `<div class="tab ${t.on?'on':''} ${t.hov?'hov':''} ${q?'q':''} ${t.tiny?'tiny':''}" style="${t.w?`width:${t.w}px`:''}">${g(t.ic||'folder',13)}<span class="tl ell">${t.t}</span><span class="x">${g('close',8.5)}</span></div>`}).join('');
K.crumbs=(c,o={})=>{const n=c.length,mid=i=>n>=5&&i>=1&&i<=n-3;let h='';c.forEach((s,i)=>{h+=`<span class="crumb ${i==n-1?'last':''} ${o.hov===i?'hov':''} ${mid(i)?'mid':''}">${s}</span>`;if(i<n-1)h+=`<span class="cchev ${o.chev===i?'hov':''} ${mid(i)?'mid':''}">${g('cright',12)}</span>`;if(n>=5&&i==n-3)h+=`<span class="crumb dots">…</span><span class="cchev dots">${g('cright',12)}</span>`});return h};
K.side=(o={})=>{
 const c=o.closed||{},s=o.sel||'',off=o.off||[];
 const row=(k,t,x='')=>`<div class="srow ${s===t?'sel':''} ${o.hov===t?'hov':''} ${o.drop===t?'drop':''} ${off.includes(t)?'off':''}">${fi(k)}<span class="ell">${t}</span>${x}</div>`;
 const head=(t,open)=>`<div class="sec">${t}${g(open?'cdown':'cright',12)}</div>`;
 const drv=(k,t,pct,free,full)=>`<div class="srow drive ${s===t?'sel':''}">${fi(k)}<div class="dl"><div class="ell">${t}</div><span class="dbar ${full?'full':''}"><i style="width:${pct}%"></i></span><span class="dfree">${free}</span></div></div>`;
 let h=head('Pinned',!c.pinned);
 if(!c.pinned)h+=row('home','Home')+row('desktop','Desktop')+row('downloads','Downloads')+row('documents','Documents')+row('pictures','Pictures')+(o.first?row('music','Music')+row('videos','Videos'):row('folder','Projects')+row('folder','mdfile'));
 h+=head('Drives',!c.drives);
 if(!c.drives)h+=drv('cdrive','Windows (C:)',73,'128 GB free')+drv('drive','Data (D:)',66,'612 GB free')+drv('usb','KINGSTON (E:)',96,'2.1 GB free',1);
 h+=head('Network',!c.net);
 if(!c.net)h+=row('net','media (\\\\nas) (Z:)',off.length?`<span class="pinx" style="font-size:11px">offline</span>`:'')+row('net','\\\\nas\\backup');
 h+=head('Recent',!!o.recent);
 if(o.recent)h+=row('folder','2026-10 Kapadokya')+row('folder','Invoices')+row('folder','crates');
 h+=head('Folders',!!o.tree);
 if(o.tree)h+=o.tree.map(([d,t,open,k])=>`<div class="srow ${s===t?'sel':''}" style="padding-left:${12+d*14}px">${open===null?'<span style="width:12px;margin:0 -4px 0 -6px"></span>':`<span class="tchev">${g(open?'cdown':'cright',12)}</span>`}${fi(k||'folder')}<span class="ell">${t}</span></div>`).join('');
 return `<div class="side">${h}</div>`};
K.head=(o={})=>{const h=o.head||['Name','Date modified','Type','Size'];const si=o.sort??0;return `<div class="lh" style="${o.cols?`--cols:${o.cols}`:''}">${h.map((t,i)=>`<div class="${t==='Size'?'r':''}">${t}${i===si?g(o.desc?'cdown':'cup',10):''}</div>`).join('')}</div>`};
K.rows=(rows,o={})=>{const sel=o.sel||[],hl=o.hl;const mark=n=>{if(!hl)return n;const i=n.toLowerCase().indexOf(hl.toLowerCase());return i<0?n:n.slice(0,i)+'<span class="hl">'+n.slice(i,i+hl.length)+'</span>'+n.slice(i+hl.length)};
 return rows.map((r,i)=>{const x=r[5]||{};const d=x.d||0;const ch=o.tree?(r[1]==='folder'?`<span class="tchev">${g(x.exp?'cdown':'cright',12)}</span>`:'<span class="tchev"></span>'):'';
 if(x.load)return `<div class="row" style="${o.cols?`--cols:${o.cols}`:''}"><div class="cn" style="padding-left:${8+d*16+20}px"><span class="loading">Loading…</span></div></div>`;
 return `<div class="row ${sel.includes(i)?'sel':''} ${o.hov===i?'hov':''} ${o.foc===i?'foc':''} ${o.drop===i?'drop':''} ${x.cut?'cut':''} ${x.dim?'dim':''}" style="${o.cols?`--cols:${o.cols}`:''}"><div class="cn" style="${d?`padding-left:${8+d*16}px`:''}">${ch}${fi(r[1])}<span class="ell">${x.html||mark(r[0])}</span></div>${r.slice(2,2+((o.head||[1,1,1,1]).length-1)).map((c,j)=>`<div class="num ${(o.head?o.head[j+1]:['','','Size'][j])==='Size'?'r':''} ell">${c}</div>`).join('')}</div>`}).join('')};
K.details=(rows,o={})=>K.head(o)+`<div class="rows">${K.rows(rows,o)}${o.scroll?'<div class="scrollb"></div>':''}</div>`;
K.grid=(items,o={})=>`<div class="grid">${items.map((r,i)=>{const pic=r[1]==='image'&&!r[2]?thumb(i,i%4==1?64:96,i%4==1?96:72):fi(r[1],64);return `<div class="cell ${(o.sel||[]).includes(i)?'sel':''} ${o.hov===i?'hov':''}"><div class="pic">${r[2]==='pending'?`<span style="opacity:.45">${fi('image',64)}</span>`:pic}</div><div class="nm">${r[0]}</div></div>`}).join('')}</div>`;
K.btn=(ic,o={})=>`<span class="b ${o.lbl?'lbl':''} ${o.dis?'dis':''} ${o.hov?'hov':''} ${o.on?'on':''}">${g(ic)}${o.lbl?`<span>${o.lbl}</span>`:''}${o.cv?`<span class="cv">${g('cdown',10)}</span>`:''}${o.tip?`<span class="tipk" style="${o.tipr?'right:0':'left:0'}">${o.tip}</span>`:''}</span>`;
K.status=(o={})=>{const v=o.view||'details',t=(n,ic)=>`<span class="vt ${v===n?'on':''}">${g(ic,14)}</span>`;return `<div class="status"><span>${o.left||'23 items'}</span><span class="sp"></span>${o.pill?`<span class="pill"><span class="ring"></span>${o.pill}</span>`:''}<span>${o.free??'612 GB free'}</span>${t('details','list')}${t('grid','grid')}${t('tree','tree')}</div>`};
K.win=(o={})=>{
 const tabs=o.tabs||[{t:'mdfile',on:1}];
 const sel=!!o.sel, h=o.hovBtn||'';
 const addr=o.addr||`<div class="addr">${K.crumbs(o.crumbs||['This PC','Data (D:)','Projects','mdfile'],o.crumbOpt)}</div>`;
 const srch=o.srch||`<div class="srch">${g('search',14)}<span>Search</span></div>`;
 const bar=`<div class="bar">${K.btn('back')}${K.btn('fwd',{dis:!o.fwd})}${K.btn('up')}${K.btn('reload')}${addr}${srch}`+
  K.btn('newfolder',{lbl:'New',cv:1})+'<span class="sep"></span>'+K.btn('cut',{dis:!sel})+K.btn('copy',{dis:!sel})+K.btn('paste',{dis:!o.clip})+K.btn('rename',{dis:!sel})+K.btn('del',{dis:!sel})+
  (o.split?'<span class="sep"></span>'+K.btn('toother',{lbl:'Copy to '+o.split,dis:!sel,hov:h==='copyto',tip:h==='copyto'?'Copy the selection to the other pane <kbd>Ctrl+Shift+→</kbd>':'',tipr:1})+K.btn('toother',{lbl:'Move',dis:!sel}):'')+
  '<span class="sep"></span>'+K.btn('view',{lbl:o.narrow?'':'View',cv:1,hov:h==='view'})+K.btn('split',{on:!!o.split,hov:h==='split',tip:h==='split'?'Split this tab into two panes <kbd>Ctrl+Shift+S</kbd>':'',tipr:1})+K.btn('more',{hov:h==='more'})+(o.barx||'')+`</div>`;
 return (o.cap?`<div class="wcap">${o.cap}</div>`:'')+`<div class="win ${o.split?'issplit':''}" ${o.attrs||''}><div class="tr"><div class="logo"><svg width="14" height="14" viewBox="0 0 16 16"><path d="${G.folder}" fill="#fff"/></svg></div><div class="tabs">${K.tabs(tabs)}<div class="tabplus">${g('plus',12)}</div>${o.tabx||''}</div><div class="caps"><span>${g('min',10)}</span><span>${g('max',10)}</span><span>${g('wclose',10)}</span></div></div>${bar}<div class="bodyr ${o.side===false?'noside':''}">${o.side===false?'':K.side(o.side||{sel:'mdfile'})}<div class="main">${o.main||''}</div></div>${K.status(o.status||{})}${o.over||''}</div>`};

/* ---- page chrome: toggles, prev/next, note ---- */
K.read=()=>{const q=new URLSearchParams(location.search);const ls=k=>{try{return localStorage.getItem('mdfile-mock-'+k)}catch(e){return null}};
 K.st={look:q.get('look')||ls('look')||'a',icons:q.get('icons')||ls('icons2')||'own',theme:q.get('theme')||ls('theme')||'light'};K.isThumb=q.get('thumb')==='1'};
K.qs=()=>`?look=${K.st.look}&icons=${K.st.icons}&theme=${K.st.theme}`;
K.apply=()=>{document.querySelectorAll('.win').forEach(w=>{if(!w.hasAttribute('data-fl'))w.dataset.look=K.st.look;else w.dataset.look=w.getAttribute('data-fl');if(!w.hasAttribute('data-fi'))w.dataset.icons=K.st.icons;else w.dataset.icons=w.getAttribute('data-fi');w.dataset.theme=K.st.theme});
 document.body.classList.toggle('lt',K.st.theme==='light');document.body.classList.toggle('thumb',!!K.isThumb);
 document.querySelectorAll('.tg button').forEach(b=>b.classList.toggle('on',K.st[b.dataset.k]===b.dataset.v));
 document.querySelectorAll('a[data-nav]').forEach(a=>a.href=a.dataset.nav+K.qs());
 document.querySelectorAll('iframe[data-src]').forEach(f=>{const u=f.dataset.src+K.qs()+'&thumb=1';if(f.getAttribute('src')!==u)f.src=u})};
K.set=(k,v)=>{K.st[k]=v;try{localStorage.setItem('mdfile-mock-'+(k==='icons'?'icons2':k),v)}catch(e){};try{history.replaceState(null,'',location.pathname+K.qs()+(K.isThumb?'&thumb=1':''))}catch(e){};K.apply()};
K.toggles=()=>[['look','Look',[['a','A · mdview family'],['b','B · Fluent-like']]],['icons','Icons',[['own','drawn'],['sys','system']]],['theme','Theme',[['light','light'],['dark','dark']]]].map(([k,l,vs])=>`<span class="tg"><span>${l}</span>${vs.map(([v,t])=>`<button data-k="${k}" data-v="${v}" onclick="K.set('${k}','${v}')">${t}</button>`).join('')}</span>`).join('');
K.page=(id,html,note='')=>{K.read();const i=PAGES.findIndex(p=>p[0]===id),p=PAGES[i],pv=PAGES[i-1],nx=PAGES[i+1];document.title='mdfile mockup · '+p[1];
 document.body.insertAdjacentHTML('beforeend',`<div class="meta"><a data-nav="index.html">← Gallery</a>${pv?`<a data-nav="${pv[0]}.html">‹ prev</a>`:''}${nx?`<a data-nav="${nx[0]}.html">next ›</a>`:''}<b>${p[0].slice(0,2)} · ${p[1]}</b><span class="sp"></span>${K.toggles()}</div><div class="stage">${html}</div><div class="note"><h2>What this shows</h2>${p[2]}<h2>Decision it informs</h2>${p[3]}${note}</div>`);K.apply()};
