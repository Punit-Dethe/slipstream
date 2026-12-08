# Testing Rich Formats & Quick Transforms

This guide walks through testing Slipstream's rich clipboard capture (HTML and RTF), **Paste as plain text**, and **Quick transforms**.

## Prerequisites

- Slipstream running with the Shelf enabled.
- A source app with formatted text (any web browser, Microsoft Word, Google Docs, or Notion).
- A rich-text destination app (Microsoft Word, Google Docs, WordPad, Apple Notes, or LibreOffice Writer).
- A plain-text destination app (Notepad, VS Code, or a terminal) for comparison.

---

## 1. Copy formatted text and verify formatting is preserved

1. Open a web page (e.g. a Wikipedia article or documentation page) or a Word document containing **bold**, *italic*, headings, bullet lists, or links.
2. Select a formatted section and press **Ctrl+C** (**Cmd+C** on macOS).
3. Open the Slipstream Shelf and locate the new clip in **History**:
   - The card shows a small rich-format indicator and the plain-text summary.
   - Click the card (or press **Space**) to open the **Preview** panel.
   - Confirm the preview header shows an **HTML**, **RTF**, or **Rich text** badge next to the **Text** chip, along with a **Paste as plain text** button.
   - Notice the preview displays readable plain text (Slint does not render HTML), and long clips scroll smoothly to the end with a scrollbar on the right.
4. Click into **Word** or **Google Docs**, open the Shelf, select the rich clip, and press **Enter** (or click **Copy** in the preview header and paste).
5. **Expected result:** Bold, italics, headings, links, and list structure paste cleanly into Word / Google Docs—matching what you originally copied.

> **Tip:** To test RTF specifically, copy formatted text from **WordPad** or **Microsoft Word** (which places both RTF and HTML on the clipboard) and verify the preview header displays **RTF** or **Rich text**.

---

## 2. Test "Paste as plain text"

Slipstream lets you strip rich formatting on demand without changing the stored clip:

- **From the preview header:** Open the rich clip in the preview panel and click **Paste as plain text**.
- **From the right-click menu:** Right-click the rich card and choose **Copy as plain text**.
- **From the keyboard:** Focus the rich card and press **Shift+Enter** (or **Shift+double-click** the card).

**Verify:**
1. Paste into **Word** or **Google Docs**.
2. **Expected result:** Only unformatted plain text is pasted—no bold, font size, colors, or hyperlinks.
3. Re-open the clip in the preview panel and confirm the **HTML / RTF / Rich text** badge is still present (the stored formatting was not lost).

---

## 3. Rename vs. edit a rich clip

- **Renaming preserves rich formatting:** Focus a rich clip and press **Ctrl+R** (**Cmd+R** on macOS), or open its preview and click **Edit** (or click the title), change only the **title** field at the top, and save (**Ctrl+S** / **Ctrl+Enter**). Re-open the preview: the **HTML / RTF / Rich text** badge is still there and pasting into Word still preserves formatting.
- **Editing the body replaces rich formatting:** Press **Ctrl+E** (**Cmd+E** on macOS) or click **Edit** again, modify the body text (the footer notes *"Saving text replaces rich formatting"*), and save. The clip becomes a clean plain-text clip reflecting your edits.

---

## 4. Test Quick Transforms

Quick transforms copy a transformed version of a clip directly to your clipboard without mutating the original item in History.

### Text transforms
1. Copy a messy multi-line text snippet, e.g.:
   ```
     hello   world
     second   line
   ```
2. Right-click the card in the Shelf and open **Transform & copy**:
   - **UPPERCASE** → `HELLO   WORLD ...`
   - **lowercase** → `hello   world ...`
   - **Title Case** → `Hello World ...`
   - **Trim & clean whitespace** → collapses extra spaces and trims leading/trailing whitespace.
   - **Join lines** → joins all lines into a single line separated by spaces.
3. Paste into Notepad/VS Code after each transform and confirm the toast matches (e.g. *Copied UPPERCASE*).

### Link transform
1. Copy a URL with tracking parameters, e.g.:
   `https://example.com/article?id=42&utm_source=newsletter&utm_medium=email&fbclid=abc123`
2. Right-click the link card → **Transform & copy** → **Strip tracking parameters**.
3. Paste into a browser or editor.
4. **Expected result:** `https://example.com/article?id=42` (`utm_*` / `fbclid` removed, meaningful query params kept).

### Color transforms
1. Copy a hex color such as `#C19AFA`.
2. Right-click the color card → **Transform & copy**:
   - **Copy as HEX** → `#C19AFA`
   - **Copy as RGB** → `rgb(193, 154, 250)`
   - **Copy as HSL** → `hsl(264, 91%, 79%)`
3. Paste each result to confirm the converted format.
