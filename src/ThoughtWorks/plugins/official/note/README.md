# Note

Official ThoughtWorks IDE plugin for editing `.note` rich-text documents powered by **DishUI `RichTextEditor`**.

## Features

- **Rich editing out of the box**: Headings, bold/italic/underline, checklists, tables, code blocks, links, images, and callouts.
- **Slash commands & bubble toolbar**: Type `/` anywhere to insert blocks quickly, or select text to format and add inline comments.
- **Focus mode**: Hide the top formatting bar with one click for distraction-free writing.
- **Seamless IDE sync**: Changes sync bidirectionally with the underlying `.note` JSON file so Undo/Redo, Split view, Git diff, and IDE themes all work naturally.
- **One-click export**: Export any note to Markdown (`.md`) or standalone HTML (`.html`).
- **Live stats**: Real-time word count, character count, and estimated reading time.

## File format

`.note` files are human-readable JSON documents:

```json
{
  "version": 1,
  "title": "Project Notes",
  "content": "<p>Hello world</p>",
  "comments": []
}
```

Empty `.note` files and plain text / HTML files are also opened gracefully without errors.
