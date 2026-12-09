use super::*;
fn excluded(path: &str, paths: &[String]) -> bool {
    paths
        .iter()
        .any(|p| path == p || path.starts_with(&format!("{p}/")))
}
fn content(path: &str) -> bool {
    path.ends_with("Cargo.toml")
        || path.ends_with("package.json")
        || path.starts_with("migrations/") && path.ends_with(".sql")
        || (path.starts_with("apps/api/src/")
            || path.starts_with("crates/remote-session-server/src/")
            || path.starts_with("crates/remote-session-protocol/src/")
            || path.starts_with("crates/tricktic-memory/src/")
            || path.starts_with("crates/memory-protocol/src/"))
            && path.ends_with(".rs")
        || path.starts_with("packages/contracts/")
            && (path.ends_with(".json") || path.ends_with(".ts"))
        || (path.starts_with("docs/decisions/")
            || path.starts_with("docs/adrs/")
            || path.starts_with("docs/specs/")
            || path.starts_with("orchestration/board/"))
            && path.ends_with(".md")
        || path == "docs/README.md"
}
impl Checkout {
    async fn files(
        &self,
        commit: &str,
        board: bool,
        exclusions: &[String],
        coverage: &mut Vec<String>,
    ) -> std::result::Result<Vec<ReferenceSourceFile>, Failure> {
        let bytes = self
            .command(&["ls-tree", "-r", "-z", "--full-tree", commit], None)
            .await?;
        let mut files = Vec::new();
        let mut objects = Vec::new();
        for entry in bytes.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            let entry = std::str::from_utf8(entry).map_err(|_| Failure::InvalidOutput)?;
            let (info, path) = entry.split_once('\t').ok_or(Failure::InvalidOutput)?;
            if !valid_path(path) {
                return Err(Failure::Refused);
            }
            let mut fields = info.split_whitespace();
            let mode = fields.next().unwrap_or("");
            let kind = fields.next().unwrap_or("");
            let oid = fields.next().unwrap_or("");
            if !valid_commit(oid) {
                return Err(Failure::InvalidOutput);
            }
            if board != path.starts_with("orchestration/board/") {
                continue;
            }
            if excluded(path, exclusions) {
                coverage.push("excluded_sources".into());
                continue;
            }
            if kind != "blob" || !matches!(mode, "100644" | "100755") {
                coverage.push("unsupported_git_entry".into());
                continue;
            }
            files.push(ReferenceSourceFile::new(path, ""));
            if content(path) {
                objects.push((files.len() - 1, oid.to_owned()));
            }
        }
        if files.len() > 100_000 {
            return Err(Failure::Permanent);
        }
        if objects.is_empty() {
            return Ok(files);
        }
        let input = objects
            .iter()
            .map(|(_, id)| format!("{id}\n"))
            .collect::<String>()
            .into_bytes();
        let bytes = self.command(&["cat-file", "--batch"], Some(input)).await?;
        let mut offset = 0;
        for (index, oid) in objects {
            let end = bytes[offset..]
                .iter()
                .position(|b| *b == b'\n')
                .ok_or(Failure::InvalidOutput)?
                + offset;
            let h = std::str::from_utf8(&bytes[offset..end])
                .map_err(|_| Failure::InvalidOutput)?
                .split_whitespace()
                .collect::<Vec<_>>();
            if h.len() != 3 || h[0] != oid || h[1] != "blob" {
                return Err(Failure::InvalidOutput);
            }
            let size = h[2].parse::<usize>().map_err(|_| Failure::InvalidOutput)?;
            offset = end + 1;
            let end = offset
                .checked_add(size)
                .filter(|n| *n < bytes.len())
                .ok_or(Failure::InvalidOutput)?;
            if size > 1024 * 1024 {
                coverage.push("source_size_limit".into());
            } else if let Ok(s) = std::str::from_utf8(&bytes[offset..end]) {
                files[index].content = s.to_owned();
            } else {
                coverage.push("non_utf8_source".into());
            }
            if bytes[end] != b'\n' {
                return Err(Failure::InvalidOutput);
            }
            offset = end + 1;
        }
        Ok(files)
    }
    async fn history(
        &self,
        commit: &str,
        exclusions: &[String],
    ) -> std::result::Result<Vec<HistoryReferenceRecord>, Failure> {
        if self.history_limit == 0 || self.history_limit > 200 {
            return Err(Failure::Refused);
        }
        let count = format!("--max-count={}", self.history_limit);
        let bytes = self
            .command(
                &[
                    "log",
                    "--first-parent",
                    &count,
                    "--format=%H%x1f%s%x1f%b%x1e",
                    commit,
                ],
                None,
            )
            .await?;
        let text = String::from_utf8(bytes).map_err(|_| Failure::InvalidOutput)?;
        let mut result = Vec::new();
        for entry in text.split('\u{1e}').filter(|v| !v.trim().is_empty()) {
            let mut fields = entry.trim().splitn(3, '\u{1f}');
            let c = fields.next().ok_or(Failure::InvalidOutput)?;
            if !valid_commit(c) {
                return Err(Failure::InvalidOutput);
            }
            let title = fields.next().unwrap_or("");
            let body = fields.next().unwrap_or("");
            let paths = self
                .command(
                    &[
                        "diff-tree",
                        "--root",
                        "--first-parent",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        "-z",
                        c,
                    ],
                    None,
                )
                .await?;
            let paths = paths
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| {
                    std::str::from_utf8(p)
                        .map(str::to_owned)
                        .map_err(|_| Failure::InvalidOutput)
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if paths.is_empty()
                || paths
                    .iter()
                    .any(|p| !valid_path(p) || excluded(p, exclusions))
            {
                continue;
            }
            let number = title
                .split('#')
                .nth(1)
                .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|s| s.parse::<u64>().ok());
            result.push(HistoryReferenceRecord {
                source_kind: ReferenceSourceKind::PullRequest,
                source_ref: number
                    .map(|n| format!("pull_request:{n}"))
                    .unwrap_or_else(|| format!("git_commit:{c}")),
                source_revision: c.into(),
                title: title.into(),
                summary: if body.trim().is_empty() {
                    title.into()
                } else {
                    body.into()
                },
                anchor: ReferenceAnchor::new(&paths[0], 1, 1),
                touched_paths: paths,
                metadata: json!({"merge_commit":c,"history_source":"git"}),
            });
        }
        Ok(result)
    }
    pub async fn snapshot(
        &self,
        commits: &Commits,
        exclusions: &[String],
    ) -> std::result::Result<Snapshot, Failure> {
        if !valid_commit(&commits.main)
            || commits.board.as_deref().is_some_and(|c| !valid_commit(c))
        {
            return Err(Failure::Refused);
        }
        let mut coverage = vec![
            "run_history_unavailable".into(),
            "bounded_git_history".into(),
        ];
        let files = self
            .files(&commits.main, false, exclusions, &mut coverage)
            .await?;
        let boards = if let Some(c) = &commits.board {
            self.files(c, true, exclusions, &mut coverage)
                .await?
                .into_iter()
                .filter_map(|f| parser::parse_board(&f, c))
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        let history = self.history(&commits.main, exclusions).await?;
        let mut batch = build_reference_batch(&commits.main, &files, &boards, &history)
            .map_err(|_| Failure::InvalidOutput)?;
        // Incomplete inputs never become "complete" merely because some rows parsed.
        for s in &mut batch.sections {
            if s.status == ReferenceIndexStatus::Complete
                && (s.kind == ReferenceIndexKind::History
                    || !exclusions.is_empty()
                    || coverage.iter().any(|c| {
                        matches!(
                            c.as_str(),
                            "source_size_limit" | "non_utf8_source" | "unsupported_git_entry"
                        )
                    }))
            {
                s.status = ReferenceIndexStatus::Partial;
                s.error = Some("partial_source_coverage".into());
            }
        }
        coverage.sort();
        coverage.dedup();
        let snapshot = Snapshot {
            identity: self.identity.clone(),
            commits: commits.clone(),
            batch,
            coverage,
        };
        snapshot.validate().map_err(|_| Failure::InvalidOutput)?;
        Ok(snapshot)
    }
}
