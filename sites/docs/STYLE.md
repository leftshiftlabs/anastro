# Writing the docs

These pages are for people who use and run Anastro. `docs/spec.md` is the design
spec; the docs explain how to get things done, and link to the spec for depth.

- **Task first.** Lead with what the reader wants to do, then the commands that do
  it, then what happens. Headings name tasks or things ("Roll back a thread",
  "Backups"), in sentence case.
- **Document what works today.** The spec describes plans as well as what's built;
  each section's "What's built so far" and "Not yet" notes say which is which. If
  something is planned but not built, leave it out, or put it in a
  `:::note[Not yet]` aside when a reader would otherwise go looking for it.
- **Every command must exist.** Check `anastroctl <cmd> --help` (or
  `pnpm gen:cli`'s output in `reference/cli.md`) before showing one. Show real
  flags, and placeholders as `<machine>`, `<ticket>`.
- **No spec section numbers** (`§14.7`) in the text. Link to the spec on GitHub
  when the reader may want the full design:
  `https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#147-rollback-and-fork`.
- **Plain words.** Second person, present tense, active voice. Name things by
  what they do for the reader (a machine "stops and frees its compute"), not by
  internals (leases, epochs) unless the page is about internals.
- **Short pages.** One topic per page, a short intro saying what it covers, and
  links to the next step. Prefer a table or a list to a long paragraph.
- **Front matter:** `title`, `description` (one sentence), and
  `sidebar.order` to place the page within its group.
- **Links** between pages are root-relative with a trailing slash:
  `/using/threads/`.
- Use Starlight's asides (`:::note`, `:::tip`, `:::caution`, `:::danger`) sparingly,
  and `<Steps>` (from `@astrojs/starlight/components`, in `.mdx` files) for a
  procedure the reader follows in order.
