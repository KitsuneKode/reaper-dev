# Working on Reaper Studio (for coding agents)

Reaper is a Wayland/Hyprland screen & screenshot studio: Rust core + bridge (`crates/`), React + Tailwind v4 frontend (`src/`), Electron wrapper (`electron/`), and Astro site (`site/`).

## Read first

- [DESIGN.md](DESIGN.md) and [src/styles/tokens.css](src/styles/tokens.css): visual, motion, and audio rules. Never introduce raw color/font-size literals in `src/styles/app.css` or native `title=` attributes in `.tsx` (always wrap in `<Hint>`).
- [.oxlintrc.json](.oxlintrc.json): `@shadcn/lint` enforces `shadcn/no-restyle` — keep custom CSS classes off `<Button>` / `<PopoverContent>` (use layout utilities or wrap inside a child element).

## Required checks before pushing

Run the fast local gate (~4 s) before every push (installed automatically via `.githooks/pre-push`):

```sh
bun run tokens:check
bunx tsc --noEmit
bunx oxfmt --check src tests
bunx oxlint --deny-warnings src tests
bun test
bunx react-doctor . --no-dead-code --offline </dev/null  # must report Score: 100 / 100
```

For full verification (Rust + frontend + site + screenshot parity + shellcheck):

```sh
./bin/reaper-gate
```

## Git remotes

- Push **ONLY** to `origin` (`KitsuneKode/reaper-dev.git`). Never push to `kiroween` (frozen competition repo).
- Use `bun` (never `npm`) for package management and scripts.
