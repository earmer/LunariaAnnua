# Lunaria CommonMark Demo

A **CommonMark 0.31.2** Markdown-to-HTML parser written in *Lunaria*.

---

## Features Verified

1. ATX & Setext headings
2. Fenced & indented code blocks
3. Block quotes & nested lists
   - Tight list item with `inline code`
   - Link to [Lunaria][repo]

> "Language completeness is best tested by writing a real parser."

```luna
pub fn greet(name: str) -> str
    return f"Hello, {name}!"
end
```

[repo]: https://github.com/earmer/LunariaAnnua "Lunaria Annua"
