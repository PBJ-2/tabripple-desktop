# Chrome parity scenarios

> This public repository does not include the GUI test harness (`app/tests/gui`) that the commands below refer to.
> Use the scenario table as a manual checklist.

Everyday Chrome behaviour that TabRipple Desktop (CEF 8078, Chromium 156, Chrome runtime, plus the Rust controller) must keep.
Code audits miss the silent losses (a link opening a window, a dead menu, a prompt that never appears), so each row is checked by behaviour.

- Run: `desktop/app/tests/gui/run.sh parity` (the phase only runs when named). Test bundle first: `desktop/app/build.sh --test-switches`.
  - `PARITY_GROUPS=page,ui,tr,restart,quit,manual` picks groups (default: all). `PARITY_ONLY=NAV-05,WIN-` runs ids by prefix.
  - Output lines look like `[PARITY FAIL] NAV-05 ...`; the last block is a markdown table of every row.
  - Code: `desktop/app/tests/gui/src/flow/parity.rs` and `parity/`. IDs below are the same strings as in the code.
- Where it runs: only on the Agent Screen virtual display (the harness default). Nothing touches the user's screen, keyboard focus, clipboard, camera, Notification Center, or other apps.
- Reference browser: the same page-level steps also run in Chrome for Testing 156 (Playwright cache), headless with a temporary profile. A row's result line then ends with `chrome-ref PASS|FAIL`.
  When the reference also fails, the row is a test or headless limitation and is not counted as a TabRipple defect.
- Limits you must know:
  1. The app can never become the active app on the virtual display, so it has no key window. Key events (`CGEventPostToPid`) reach only app-level handlers (Cmd+Q, Ctrl+Tab); Chrome's own shortcuts (Cmd+T, Cmd+R, Cmd+1..9 ...) cannot be tested.
     The same commands are run through Chrome's toolbar buttons, the Chromium app menu (the three-dot menu), the tab context menu and the page context menu, all driven with macOS Accessibility. Shortcut dispatch itself is manual (WIN-15).
  2. Accessibility rows run the app in English (`-AppleLanguages (en)`), because they look menu items up by name. Page-level rows run in the Mac's own language (Korean here).
  3. Not run on purpose: anything that would change the user's clipboard, switch on the camera, post a notification, open another app (mailto:, tel:), or animate on a real display (minimise, full screen).
     JavaScript dialogs and the "Leave site?" question (PRM-01, PRM-02) are manual too: Chromium opens such an app-modal dialog as a 448x197pt window on the display under the mouse cursor, which is a user display, and the harness kills the app when it sees a window of 400pt or more outside the virtual display.
  4. A launch with `-AppleLanguages (en)` also carries `(en)` as a start URL, so those apps start with one stray tab. The harness opens a blank tab first and then closes the stray one, because closing the only tab ends the app (see WIN-13).

Result classes: **auto** (runs and gives PASS/FAIL), **manual** (a person checks; the note says how and why it cannot run).
Column "Check" says how: `CDP` = Chrome DevTools protocol on the test port, `AX` = Accessibility, `ref` = also run in Chrome for Testing, `FS` = looks at files or the bundle.

## 1. Windows and tabs

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| WIN-01 | App menu > New tab | A new tab opens on the new-tab page, in front | auto, AX + CDP |
| WIN-02 | App menu > New window | A second window opens | auto, AX + CDP |
| WIN-03 | Close a tab twice-navigated (A then B) with its Close button, then History > Recent tabs > that tab | The tab comes back at B with both history entries | auto, AX + CDP |
| WIN-04 | Tab menu > Pin | The tab becomes pinned (menu now offers Unpin) | auto, AX |
| WIN-05 | Tab menu > Add Tab to New Group | The tab joins a new group (menu offers Remove from Group) | auto, AX |
| WIN-06 | Tab menu > Duplicate | A second tab with the same address | auto, AX + CDP |
| WIN-07 | Tab menu > Move Tab to New Window | The tab moves to its own window | auto, AX + CDP |
| WIN-08 | Press the Tab search button | The Tab Search bubble (`chrome://tab-search`) opens | auto, AX + CDP |
| WIN-09 | Three tabs, last one active, Ctrl+Tab then Ctrl+Shift+Tab | Next tab (wraps to the first), then the previous tab. TabRipple no longer replaces Ctrl+Tab: it is Chrome's next tab (hidden menu items carry the key so it also works when the app has no key window). "The tab used just before" stays as the menu item TabRipple > 직전 탭으로 전환 | auto, key + CDP |
| WIN-10 | Pin a tab, Cmd+Q, relaunch | The tab is pinned again | auto, AX, relaunch |
| WIN-11 | Two windows (3 and 2 tabs, one active each), Cmd+Q, relaunch | Both windows with their tabs and active tabs | auto, FS + CDP, relaunch. The active tabs are judged from the session file written at quit; after the relaunch only the tabs are judged, because the English-UI launch argument `(en)` becomes a start URL and the app deliberately keeps a start tab in front (`core/src/session.rs` `keeps_start_tabs`) |
| WIN-12 | Move and resize a window, Cmd+Q, relaunch | Same position and size | auto, CDP, relaunch |
| WIN-13 | Close the last tab of the last window | The window closes, the app keeps running (Dock click opens a window). The session keeps that last window, so quitting with no window and relaunching restores it (`lifecycle` phase checks both, and the Dock click through the `reopen` self-event) | auto, CDP |
| WIN-14 | Drag a tab out to a window / into another window | The tab keeps page, scroll, history | manual |
| WIN-15 | Shortcuts: Cmd+T/W/N/Shift+T, Cmd+1..9, Cmd+Option+arrows, Cmd+L/F/R/P/D/Y/[ ]/+/-/0, Cmd+Option+I/U | Each does what Chrome does | manual (no key window on the virtual display; SYS-01 checks the menu bar side) |
| WIN-16 | Minimise (Cmd+M), restore from the Dock | Window returns with its page | manual |
| WIN-17 | Full screen for the window and for an HTML5 video | Native full screen | manual |
| WIN-18 | Archive a tab (30+ open), then reopen it | The page returns with history | manual |

## 2. Navigation

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| NAV-02 | Click a plain link | Same tab navigates; no new tab or window | auto, CDP, ref |
| NAV-03 | Click target=_self, target=_top, onclick `location.href`, `javascript:` href, button `location=` | Same tab navigates | auto, CDP, ref |
| NAV-04 | Click links inside an iframe: in-frame, target=_top | Frame navigates / top page navigates | auto, CDP, ref |
| NAV-05 | Click target=_blank | One new foreground tab, same window, `opener` is null, Referer sent | auto, CDP, ref |
| NAV-06 | Click rel=noopener, rel=noreferrer links | No opener / no Referer | auto, CDP, ref |
| NAV-07 | Click a link that calls `window.open(url)` | New tab in same window, `opener` kept, `postMessage` reaches the opener | auto, CDP, ref |
| NAV-08 | `window.open(url,'','width=500,height=600')` after a click | A separate popup window | auto, CDP, ref |
| NAV-09 | `window.open` from a timer (no gesture) | Blocked, returns null, no tab | auto, CDP, ref |
| NAV-10 | Click target=named twice | The same named tab is reused | auto, CDP, ref |
| NAV-11 | Middle-click a link | New background tab | auto, CDP, ref |
| NAV-12 | Cmd+click a link | New background tab | auto, CDP, ref |
| NAV-13 | Shift+click a link | New window | auto, CDP, ref |
| NAV-14 | Cmd+Shift+click a link | New foreground tab | auto, CDP, ref |
| NAV-15 | Alt+click a link | The target is downloaded | auto, CDP, ref |
| NAV-16 | Submit a GET form | Same tab, query string sent | auto, CDP, ref |
| NAV-17 | Submit a POST form, go elsewhere, Back | Body delivered once; Back does not resend it silently ("Confirm Form Resubmission") | auto, CDP, ref |
| NAV-18 | Submit a POST form with target=_blank | One new tab with the POST result | auto, CDP, ref |
| NAV-19 | Open a 301/302/307 redirect chain | Final page loads, cookies set on each hop are stored | auto, CDP, ref |
| NAV-20 | Open a server 404 and 500 page | The server's own body is shown | auto, CDP, ref |
| NAV-21 | Open a port nobody listens on | Chrome error page (ERR_CONNECTION_REFUSED) | auto, CDP, ref |
| NAV-22 | Open an unknown host | Chrome error page (ERR_NAME_NOT_RESOLVED) | auto, CDP, ref |
| NAV-23 | Reload; hard reload | Reload revalidates (If-None-Match); hard reload sends no validators, `Cache-Control: no-cache` | auto, CDP, ref |
| NAV-24 | `pushState`, hash change, Back, Back, Forward | History moves through each entry | auto, CDP, ref |
| NAV-25 | Open a `file://` page | The page loads | auto, CDP, ref |
| NAV-26 | Click `<a download>` | File saved to the download folder, tab stays | auto, CDP + FS, ref |
| NAV-27 | Click a Content-Disposition attachment link | File saved, tab stays | auto, CDP + FS, ref |
| NAV-28 | Open a PDF | Built-in PDF viewer (extension frame) loads | auto, CDP, ref |
| NAV-29 | Open `view-source:` of a page | The HTML source is shown | auto, CDP, ref |
| NAV-30 | Open `chrome://` version, history, downloads, bookmarks, extensions, settings, flags, password-manager, gpu, inspect, net-export, chrome-urls, management, newtab, about | Each page opens | auto, CDP, ref |
| NAV-31 | Toolbar Back, Forward buttons | History moves | auto, AX + CDP |
| NAV-32 | Toolbar Reload button | Page is requested again | auto, AX + CDP |
| NAV-33 | Type a URL or a search in the address bar | Navigates / searches with the default engine | manual |
| NAV-34 | Type part of a visited title | History and bookmark suggestions (remote suggestions are off by design) | manual |
| NAV-35 | Pick the default search engine | Used by the address bar | manual |
| NAV-36 | Open a Safe Browsing test page | Red warning page | manual (existing phase `safebrowsing`) |
| NAV-37 | Open a link or an .html file from another app | Opens in a new tab | manual (existing phase `openurl`) |

## 3. Page features

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| PAGE-01 | App menu > Find and edit > Find | Find bar opens | auto, AX |
| PAGE-02 | App menu > Make Text Larger / Smaller | Zoom is per site; other tabs of the site follow; other hosts do not | auto, AX + CDP |
| PAGE-03 | Print to PDF (`Page.printToPDF`) | A PDF with the page text | auto, CDP + pdftotext, ref |
| PAGE-04 | Register a service worker, fetch through it | Registers, activates, answers | auto, CDP, ref |
| PAGE-05 | Check ~30 web platform APIs (WebGL, WebAssembly, Notification, USB, HID, MIDI, ...) | All a Chrome desktop offers are present | auto, CDP, ref |
| PAGE-06 | App menu > Print | Print preview (`chrome://print`) opens | auto, AX + CDP |
| PAGE-07 | App menu > More tools > Developer tools | DevTools opens | auto, AX + CDP |
| PAGE-08 | App menu > Save and Share > Save page as | Save dialog opens | auto, AX |
| PAGE-09 | Right-click blank page area, a link, a selection | Back/Forward/Reload/Save as/Print/View page source/Inspect; open link in new tab/window/incognito, save link, copy link; Copy | auto, AX |
| PAGE-10 | Zoom a site, Cmd+Q, relaunch | Zoom is kept | auto, AX, relaunch |
| PAGE-11 | Copy, cut, paste between tabs and apps | Works | manual (would overwrite the clipboard) |
| PAGE-12 | Misspell a word in a text area | Red underline and suggestions | manual |
| PAGE-13 | Open a page in another language | Translate bar; Translate changes the text | manual (reported dead) |
| PAGE-14 | Print > Save as PDF / a printer | File or paper | manual |

## 4. Media

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| MED-01 | Play an H.264 + AAC mp4 | Plays | auto, CDP, ref |
| MED-02 | Play a VP9 + Opus webm | Plays | auto, CDP, ref |
| MED-03 | Play an mp3 after a click | Plays | auto, CDP, ref |
| MED-04 | Unmuted `play()` without, then with, a click | Blocked (NotAllowedError), then allowed | auto, CDP, ref |
| MED-05 | PiP, document PiP, fullscreen, getDisplayMedia, MediaSession APIs | All available | auto, CDP, ref |
| MED-06 | Start an AudioContext after a click | `running`, time advances | auto, CDP, ref |
| MED-07 | `requestMediaKeySystemAccess('com.widevine.alpha')` | Resolves (Netflix, Disney+, TVING need it) | auto, CDP, ref |
| MED-08 | Two RTCPeerConnections, data channel | Opens | auto, CDP, ref |
| MED-09 | PiP window; video full screen | Works | manual |
| MED-10 | Play a sound; look at the tab; Mute site | Speaker icon; muted | manual (test build is `--mute-audio`) |
| MED-11 | Camera prompt with preview; screen share picker | Appear | manual (real camera) |

## 5. Forms and identity

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| FRM-01 | Read user agent, `webdriver`, plugins, PDF viewer flag, WebGL | Looks like Chrome 156: `webdriver` false, 5 plugins, WebGL context | auto, CDP, ref |
| FRM-02 | Read `navigator.languages` and the Accept-Language header | Follow the macOS language | auto, CDP, ref |
| FRM-03 | Click `<input type=file>` and choose a file | Chooser opens; the page sees the file | auto, CDP, ref |
| FRM-04 | Drop a file on a drop zone | The page sees the file | auto, CDP, ref |
| FRM-05 | Compose Korean in an input | Hangul committed | auto, CDP, ref |
| FRM-06 | `isUserVerifyingPlatformAuthenticatorAvailable()` | true on a Touch ID Mac | auto, CDP, ref (headless Chrome cannot judge) |
| FRM-07 | Click `<input type=file>` with no interception | macOS file dialog appears | auto, AX |
| FRM-08 | `navigator.credentials.create` (passkey) | A dialog appears (promise pending) | auto, AX |
| FRM-09 | Autofill an address or card | Dropdown | manual |
| FRM-10 | Save and fill a password | Save bubble; autofill | manual |
| FRM-11 | Sign in with a passkey and Touch ID | Works | manual |

## 6. Permissions and dialogs

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| PRM-01 | `alert`, `confirm`, `prompt` | Dialog; accept/dismiss values returned | manual (the app-modal dialog opens as a 448x197pt window on the display under the mouse cursor, a user display; the harness kills the app for such windows) |
| PRM-02 | Close a tab whose page has unsaved-change handlers | "Leave site?" first; Stay keeps it, Leave closes it | manual (same reason as PRM-01) |
| PRM-03 | Query permissions on a fresh site | geolocation, notifications, camera, microphone are `prompt` | auto, CDP, ref |
| PRM-04 | Open an HTTPS site with a self-signed certificate | Interstitial (`ERR_CERT_AUTHORITY_INVALID`); Proceed loads the page | auto, CDP, ref |
| PRM-05 | Open `http://user:pass@host/` | Basic credentials are sent | auto, CDP, ref |
| PRM-06 | Request geolocation, press Never allow | Prompt appears; the page gets error 1 | auto, AX + CDP |
| PRM-07 | Request notifications, press Block | Prompt appears; result `denied` | auto, AX + CDP |
| PRM-08 | Request the microphone, press Never allow | Prompt appears; NotAllowedError | auto, AX + CDP |
| PRM-09 | Request clipboard read, press Block | Prompt appears; NotAllowedError | auto, AX + CDP |
| PRM-10 | Open a 401 Basic page, type credentials, Sign in | Auth dialog; page loads | auto, AX + CDP |
| PRM-11 | Close a window / quit with a beforeunload page | Prompt in view | manual (existing phase `quit`) |

## 7. System integration

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| SYS-01 | Read the macOS menu bar | History, Bookmarks, Tab menus and Chrome's shortcut keys (Reload, Back, Reopen Closed Tab, Zoom, DevTools, ...) | auto, AX |
| SYS-02 | Read `Info.plist` | http/https schemes, HTML document type, camera/mic/location/Bluetooth usage text | auto, FS |
| SYS-03 | Read the signing entitlements | camera, audio-input, location entitlements for the hardened runtime | auto, FS |
| SYS-04 | Look for a Dock menu handler | New Window / New Incognito Window in the Dock menu | auto, FS |
| SYS-05 | Start a download, Cmd+Q | "Downloads in progress" question before quitting | auto, key + AX |
| SYS-06 | Click mailto:, tel:, zoommtg:, slack: | "Open ...?" prompt, then the other app | manual |
| SYS-07 | Click the Dock icon with no window | A window opens | manual |
| SYS-08 | Show a web notification | Notification Center toast | manual |

## 8. Profile and settings

| ID | Steps | Expected in Chrome | Check |
|---|---|---|---|
| PRF-01 | Press the bookmark star | Bookmark exists (`chrome.bookmarks`) | auto, AX + CDP |
| PRF-02 | Visit pages, open `chrome://history` | Pages listed | auto, CDP |
| PRF-03 | New Incognito window; read cookies | Own cookie jar | auto, AX + CDP |
| PRF-04 | Delete browsing data (cookies) | Cookie gone | auto, AX + CDP |
| PRF-05 | Change an ordinary setting in `chrome://settings`, relaunch | Still changed | auto, CDP, relaunch |
| PRF-06 | Switch on search suggestions, relaunch | Still on (TabRipple re-applies its own value on every launch) | auto, CDP, relaunch |
| PRF-07 | Persistent cookie and localStorage, relaunch | Kept (session cookies follow Chrome's rule) | auto, CDP, relaunch |
| PRF-08 | Create a bookmark, relaunch | Kept | auto, CDP, relaunch |
| PRF-09 | Chrome Web Store: install, enable, disable an extension | Works | manual |
| PRF-10 | Import / export bookmarks | Works | manual |

## 9. TabRipple interactions (freeze, copy, archive)

All run in TabRipple only (the reference browser has no freezer). The expectation is what a live Chrome tab would do.

| ID | Steps | Expected | Check |
|---|---|---|---|
| TR-01 | Open ~12 tabs, then two more; wait | Background tabs freeze (precondition for the rest) | auto, CDP |
| TR-02 | A page with a beforeunload handler (after a click) sits in the background | Stays live (no silent loss of unsaved work) | auto, CDP |
| TR-03 | Find in a frozen tab | Finds text; Find bar opens | auto, AX + CDP |
| TR-04 | Print a frozen tab | The PDF holds the page's text | auto, CDP + pdftotext |
| TR-05 | Bookmark a frozen active tab | Real address and title | auto, AX + CDP |
| TR-06 | Reload a frozen active tab | The real page loads | auto, AX + CDP |
| TR-07 | A tab with history A, B, C freezes and revives; Back, Forward | No internal address in history; Back goes to B, Forward to C | auto, AX + CDP |
| TR-08 | Type in input, textarea, checkbox, select; scroll inner area; leave the tab | Everything is still there | auto, CDP |
| TR-09 | Pause a video at 2 s; freeze; revive | Same position, still paused | auto, CDP |
| TR-10 | sessionStorage, localStorage, window.name, session cookie | Kept | auto, CDP |
| TR-11 | Zoom a site; freeze; revive | Zoom kept | auto, AX + CDP |
| TR-12 | Start a 30 s download; the tab freezes | Download completes | auto, CDP + FS |
| TR-13 | A page opens a login popup tab; the opener freezes; popup sends `postMessage` | The opener receives it | auto, CDP |
| TR-14 | Close a frozen tab; History > Recent tabs | The real page returns | auto, AX + CDP |
| TR-15 | Drag/duplicate a frozen tab; pinned and audible tabs | Not frozen / works | manual |
