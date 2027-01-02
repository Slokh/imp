# Building an Imprint

Put index.html at the top of a new workspace folder. Use relative paths for assets, and modules for external JS so errors reach imprint_errors. No accounts, cookies or browser storage.

## imprint.json, next to index.html
- title (60 characters) and summary (140 characters).
- look: {paper, ink, pop, voice}: three #rrggbb colors (ink at least 4.5:1 on paper) and block, round, book or pixel. Choose one that suits this Imprint and use the same colors in the page. With /imp.css the faces are 'Imp Block', 'Imp Round' (800), 'Imp Book' and 'Imp Pixel' (600).
- cover, optional: a local PNG, JPEG or WebP up to 512 KiB. imp draws one when you leave it out.
Keep it current when editing.

## Layout
Include a viewport meta tag. Adapt to the frame: 320px phones, landscape phones, Discord panels and wide desktop windows, resized live. Rearrange to use the space rather than centering a phone column, and keep the main thing in view without scrolling where possible. For an Activity the launcher shows an opening screen and reserves space for Discord's mobile controls, so don't add another top inset. For imp-styled UI use the built-in /imp.css and class="imp-ui" on the body; https://imp.house/hex/ shows examples. Its controls are light or dark to match the look's paper, and your own page colors win.

## Try it before publishing, and after every fix
A syntax check doesn't show that a game works. Keep its rules (moves, physics, scoring, winning) in their own module without document, window or imp, exporting functions that take a state and return the next. Then play it in a Code Mode cell: get the source with Bash (`(await tools.Bash({ command: 'cat my-game/rules.js' })).stdout`; node:fs in a cell doesn't see it) and run it with `new Function(source.replace(/^export /gm, '') + '; return { start, step }')()`, using your own function names. Play several whole games with scripted and random moves, or a few thousand frames. Check that it can be won and lost, that scores are right, and that nothing gets stuck, leaves the board or turns into NaN. For a reported bug, make it happen first, then show the fix stops it. One or two cells is enough; a page with no rules needs none.

## window.imp, added to every HTML page
Exact types: https://imp.house/imp.d.ts. Failures reject with Error. Players, shared state, progress and tiles need Discord sign-in, so they work only when you publish with activity: true; otherwise imp.me is null and those calls fail.
- imp.me: a string ID for this player in this Imprint, or null.
- imp.profile: null at first, then a signed-in Activity player's name, username and avatar; listen for the imp:profile window event. Store the short avatarUrl as it is in leaderboards, not image bytes.
- Shared state: await imp.get(key) (the JSON value or null), imp.set(key, value), imp.list() (a plain object). Keys are 1–64 ASCII letters, digits or ._- and can't start with a dot; 64 keys per Imprint, 4096 JSON bytes per value; imp.set(key, null) removes one. Give each player's score its own key (imp.list() reads them all), since two people changing one list at once lose a score and a list of about 15 players no longer fits. Remove finished matches. Show it when a save fails.
- Progress: load it with await imp.loadProgress() and checkpoint with await imp.saveProgress(value) (4096 JSON bytes, null clears). Save at meaningful changes, not every frame or only at close. Keep shared best scores separate, and don't reset them on resume or republish.
- imp.tile(text): call it when something happens friends would want to know (a new best, whose turn it is). One line of 48 characters on the library tile; null clears it.
- Share button, only when players make a result worth posting (a score, a drawing) or someone asks for one: check imp.canShare and call await imp.share({headline, detail}) directly from the click or tap. The player confirms a preview, then imp posts a card in the Activity's channel: a picture with the title and headline set in the look. Keep the HTML title accurate and the headline short; every field is optional. Pass image: canvas to show the finished game or drawing instead of the cover: draw the result without menus over it first, set crossOrigin = 'anonymous' on images you draw into it, and for WebGL render just before the call. image: {path, alt} shows other published artwork, and action: 'open' suits non-games.
- Tabs: with two to four sections and imp.canNavigate true, call imp.navigation({tabs: [{id, label}], active, onSelect}); onSelect shows the section and calls navigation again with it active. Keep labels short and don't build your own header or nav bar. A single screen needs none.
