# Previews

Crate: `ph-preview`. A file with more to show than its lines opens with a viewer; text kinds can still be edited. PilotHouse draws everything itself: no web view, and no codec or browser engine ships with it.

## Text kinds

A text file of one of these kinds has a switch in its toolbar between its **Source** (the editor), its **Preview** and **Split** (both, side by side). The view picked last for a kind is used for the next file of that kind, for the rest of the run (`FileView::set_view`). The preview follows typing a moment after it pauses.

| Kind | Files | Opens as | The preview |
|---|---|---|---|
| Markdown | `.md`, `.markdown`, `.mdx` | Preview | GitHub-flavored Markdown with Mermaid diagrams drawn in place (hover one to zoom it, fit it, open it large or copy its source), images (beside the document, or on the web over HTTPS), tables, tasks; links to files open them in the editor, web and mail links in the browser, and other links nothing (see Markdown below) |
| Mermaid | `.mmd`, `.mermaid` | Split | The diagram, zoomable (`mermaid-rs-renderer`, pure Rust, 23 diagram types) |
| SVG | `.svg` | Split | The drawing, zoomable |
| JSON | `.json`, `.jsonc`, `.json5`, `.geojson`… | Source | A tree: fold levels, pick a value to see its path (`$.a.b[0]`), copy the path or the value. **Format** and **Minify** reflow strict JSON without touching keys' order or numbers' spelling |
| JSON Lines | `.jsonl`, `.ndjson` | Source | One tree row per line; a bad line says why |
| YAML, TOML | `.yaml`, `.yml`, `.toml` | Source | The same tree |
| Tables | `.csv`, `.tsv` | Preview | A grid with a sticky header, row numbers, sorting by a column (numbers as numbers) and a filter; a table over 5,000 rows is filtered and sorted in the background |
| `.env` | `.env`, `.env.*`, `*.env` | Preview | Names and values, the values hidden until shown (a screenshot or a shared screen does not show secrets), copy per value |
| Logs | `.log` | Preview | Terminal colours instead of escape codes (16, 256 and true colour), and *Follow the end* |
| Patches | `.diff`, `.patch` | Source | Each file's changes, tinted (shared with the Git tab, `ph_preview::diff`) |
| Notebooks | `.ipynb` | Preview | Markdown cells rendered, code highlighted, saved outputs: text, images, errors |
| HTML | `.html`, `.htm` | Source | **Open in Browser** shows it in the workspace's browser |

## Shown only

Opened with their viewer; **Open in Default App** in the toolbar hands the file to the system.

- **Images** (PNG, JPEG, GIF with animation, WebP, BMP, ICO, TIFF, PNM): fitted to the pane, zoom with the buttons, a pinch on the trackpad, or ⌘/Ctrl and the wheel (Ctrl and a touchpad pinch on Windows), around the pointer, so the part under it stays put; actual size; size, format and file size underneath (`image_view.rs`). Images over 256 MB, 16,384 pixels a side or 100 megapixels say so instead (Open in Default App shows them). **Edit** opens the picture in [Studio](studio.md) (videos too).
- **Audio** (MP3, WAV, FLAC, Ogg Vorbis, AAC/M4A): a waveform to click and seek in, play and pause, the time, speed (`audio.rs`). Decoded by `rodio`/Symphonia in the app; the waveform keeps only the loudest sample of each stretch, so an hour-long recording takes kilobytes, not gigabytes. It plays through Core Audio or WASAPI on macOS and Windows, and on Linux through the GStreamer player the video view uses, so PilotHouse needs no ALSA library to start.
- **Video** (MP4, MOV, M4V; WebM, MKV and others where the system decodes them): play and pause (Space, K), a scrubber to click or drag, ±5 s (←/→, J/L), speed, mute (M), full screen (the button, F, or a double-click on the picture; Esc or F to leave). Full screen is a window of its own on the pane's screen showing the same player, so playback carries on where it was; the pane says the video is playing full screen meanwhile. The system's own media framework decodes and plays, sound included, and PilotHouse draws the frames with its own controls (`video/`):
  - macOS: AVFoundation (`AVPlayer` with an `AVPlayerItemVideoOutput`); frames go to the GPU as they are (`gpui::surface`), with no copy.
  - Windows: the Media Foundation media engine; each new frame is copied into a WIC bitmap. Media Foundation's DLLs are loaded when the first video opens (`video/mf.rs`), not linked: Windows N and KN editions lack them until the Media Feature Pack is installed, and PilotHouse still starts there (the view says what to install).
  - Linux: GStreamer's `playbin` with an `appsink` and a `videoflip` that stands a phone's recording upright, loaded with `libloading` when the first video opens (not linked, `video/gst.rs`), so the app starts without it. Without it, or without a codec, the view says what to install (`gstreamer1.0-plugins-good`, `gstreamer1.0-libav`).
  A tab that goes to the back pauses.
- **PDF**: every page in a column, drawn as it scrolls into view at the screen's pixel density, fit to width or zoomed (the buttons, a pinch, or ⌘/Ctrl and the wheel, around the pointer), the page number underneath (`pdf.rs`, `hayro`, pure Rust). The file is parsed once and pages are drawn from it in the background, at most 8,192 pixels a side. At most a dozen drawn pages, and 512 MB of them, stay; the textures of the rest are released. Text cannot be selected; encrypted files cannot be opened (the view says so).
- **SQLite** (`.db`, `.sqlite`, `.sqlite3`…): opened read-only; tables and views down the side, the first 5,000 rows of the one picked in the table grid (`sqlite.rs`). A view that takes over 10 seconds is stopped, and the database's own functions are not trusted (`trusted_schema` off).
- **Spreadsheets** (`.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods`): a tab per sheet, cells under the sheet's column letters, the first 20,000 rows and 1,000 columns (`spreadsheet.rs`, `calamine`). Excel files are read cell by cell, stopping at the last row shown. Dates show as dates. A workbook over 64 MB, or one that unpacks to over 256 MB, is not opened and says why.
- **Archives** (ZIP and its kin: JAR, APK, wheel, VSIX…; `.tar`, `.tar.gz`, `.tgz`, `.gz`): what is inside, with sizes, as a table. Nothing is extracted (`archive.rs`); a compressed tar is read at most 2 GB unpacked, and a single `.gz` shows the size its last bytes record.
- **Fonts** (`.ttf`, `.otf`, `.ttc`): the family at six sizes, its characters, and what it says about itself (`font.rs`). A family the system already has is shown in the installed font; the file is added to the app's fonts only otherwise.
- **Anything else binary**: a hex view, sixteen bytes a row, and what the first bytes say it is (ELF, Mach-O, PE, ZIP, SQLite…; `hex.rs`). Files over 32 MB show their start.

## Markdown

Markdown opens in **Preview**, to read: the document rendered, where any of it is selected by dragging and copied. **Source** is its text, to write it; **Split** the text with the rendering beside it, following as it is typed (**Preview | Source | Split** over the file; the view picked last opens the next file). ⌘F in Preview goes to Source, where the text is searched.

- **A long document stays quick** (`markdown.rs`). Past 64 KB it is cut into its blocks off the UI thread (`blocks.rs`: a list or a quote stays one piece, and a piece that uses `[text][label]` links or footnotes gets their definitions) and shown as a list that lays out only the blocks in view; when the text changes, only the blocks that changed are measured again. A selection there stays within a block; in a shorter document it runs across the whole text.
- **Mermaid diagrams** are drawn off the UI thread, once, and kept (`mermaid.rs`).
- **Copying** selected text gives what is read as plain text, and the same as HTML, so it pastes into a wiki, a mail or a document with its headings, tables, lists and code (`ph_ui::rich_copy`; macOS and Windows). Chat replies copy the same way.
- **What a Markdown file can ask of the app is limited**: pictures on the web are not loaded (they show as a link), and text that nests more than 32 levels deep or that the parser cannot read is shown as plain text with a note. In the data tree (JSON, YAML, TOML) *Expand all* stops at 100,000 rows.
- In **Source**, Enter at the end of a list item starts the next one (`- `, `3. `, `- [ ] `), and in an empty one ends the list.

There was a fourth view until 0.8.2, *Rich*: the document edited as formatted text, a block at a time. It is gone: reading is Preview's, and writing Markdown is done in its text.

## Size

Video uses the system's frameworks, so nothing is bundled for it. The viewers add about 6–9 MB to the binary (the PDF renderer and the audio decoders are the largest parts).
