# Synthetic preview

The whole site over invented data, for looking at screens, taking
screenshots and showing a redesign before it ships. It never reaches a memory
service and is never built into `dist`.

```sh
npm run preview:synthetic                      # http://127.0.0.1:5173/
npm run preview:screenshots -- http://127.0.0.1:5173/ out --themes dark,light --sizes 1440x900,2560x1440
```

- The model pages use the component tests' backend (`src/fake`).
  `?scenario=<name>` picks one of its states (`src/fake/scenarios.ts`).
- The memory screens use `memory-backend.ts` over `data.ts`. The data is
  seeded, so every run is the same: four projects plus personal memory, about
  1,500 memories (612 in `aurora-api`), entities and links per project, a
  review queue, pointers, procedures, test questions, health and the scorecard.
- `?offer=live` (the default) answers only the routes today's service answers
  and refuses the others with `coverage_incomplete`, as the service does
  (`crates/tricktic-memory/src/memory/service/catalog.rs`). Keep that list in
  step when the service changes. `?offer=all` answers every route the screens
  know.
- Open a project directly: `#/memory/graph?binding=bind-aurora-api`.

Behind the dev preview gateway, start it with its prefix so assets resolve:
`devgw run <name> --cwd apps/settings -- npx vite --config vite.preview.config.ts --port {port}`
(the config reads `DEVGW_BASE`).
