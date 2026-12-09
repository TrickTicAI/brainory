use super::*;
/// Stable byte-bounded pages. Page boundaries depend only on pinned input.
pub fn page_snapshot(snapshot: &Snapshot, page: i64) -> std::result::Result<Value, Failure> {
    snapshot.validate().map_err(|_| Failure::InvalidOutput)?;
    if !(0..4096).contains(&page) {
        return Err(Failure::Permanent);
    }
    let sections=snapshot.batch.sections.iter().map(|s|json!({"kind":s.kind,"status":s.status,"error":s.error.as_ref().map(|_|if s.status==ReferenceIndexStatus::Unavailable {"source_unavailable"}else{"partial_source_coverage"}),"row_count":s.rows.len(),"edge_count":s.edges.len()})).collect::<Vec<_>>();
    let mut pages = vec![Vec::<Value>::new()];
    let mut bytes = 0;
    for entry in snapshot
        .batch
        .rows()
        .map(|r| json!({"kind":"row","key":r.id,"source_path":r.anchor.path,"payload":r}))
        .chain(
            snapshot
                .batch
                .edges()
                .map(|r| json!({"kind":"edge","key":r.id,"source_path":r.anchor.path,"payload":r})),
        )
    {
        let size = serde_json::to_vec(&entry)
            .map_err(|_| Failure::InvalidOutput)?
            .len()
            + 1;
        if size > 48000 {
            return Err(Failure::Permanent);
        }
        if bytes + size > 48000 || pages.last().unwrap().len() >= 100 {
            pages.push(vec![]);
            bytes = 0;
        }
        pages.last_mut().unwrap().push(entry);
        bytes += size;
    }
    let entries = pages.get(page as usize).ok_or(Failure::Permanent)?;
    Ok(
        json!({"identity":snapshot.identity,"commits":snapshot.commits,"sections":sections,"coverage":snapshot.coverage,"page":page,"done":page as usize+1==pages.len(),"entries":entries}),
    )
}
