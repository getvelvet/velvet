//! One lookup per page. Keep provider namespaces separate and never let a
//! different episode, a missing file, or an offline library confer access.
use super::{Connection, Result, VelvetDb, int, opt_int, opt_text, text, values_clause};
use crate::{canonical_history_key, parse_tmdb_media_id, read};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleParentalEvidence {
    pub certification: Option<String>,
    /// Every distinct non-placeholder certification observed across catalog,
    /// works, local libraries, and media-server adapters so policy evaluation
    /// can always pick the strictest recognized rating independent of order.
    pub certifications: Vec<String>,
    pub local_libraries: Vec<String>,
    /// Both the whole adapter id and each qualified adapter_id/library_key.
    pub adapter_libraries: Vec<String>,
}

// Provider placeholders must not hide an actual certification in another
// source. Other unknown labels are left to the brain's rating policy.
pub fn is_placeholder_certification(raw: &str) -> bool {
    let upper = raw.trim().to_ascii_uppercase();
    let label = upper.rsplit(':').next().unwrap_or_default().trim();
    matches!(
        label.strip_prefix("RATED ").unwrap_or(label).trim(),
        "" | "NR" | "NOT RATED" | "UNRATED" | "N/A" | "APPROVED" | "PASSED"
    )
}

fn record_certification(out: &mut TitleParentalEvidence, raw: Option<String>) {
    if let Some(cert) = raw.filter(|s| !is_placeholder_certification(s)) {
        if out.certification.is_none() {
            out.certification = Some(cert.clone());
        }
        if !out
            .certifications
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&cert))
        {
            out.certifications.push(cert);
        }
    }
}

fn title_and_unit(id: &str) -> (&str, Option<i64>, Option<i64>) {
    if let Some((prefix, rest)) = id.split_once(':')
        && matches!(
            prefix,
            "series" | "anime" | "tv" | "show" | "work" | "al" | "anilist" | "imdb"
        )
        && let Some((raw, unit)) = rest.split_once(':')
        && let Some((s, e)) = unit.split_once(':')
        && let (Ok(season), Ok(episode)) = (s.parse::<u16>(), e.parse::<u32>())
    {
        return (
            &id[..prefix.len() + 1 + raw.len()],
            Some(season.into()),
            Some(episode.into()),
        );
    }
    (id, None, None)
}

fn inventory_params(
    n: usize,
    id: &str,
    work_id: Option<i64>,
    catalog_imdb: Option<&str>,
) -> [crate::sqlite::Value; 11] {
    let (title, season, episode) = title_and_unit(id);
    let tmdb = parse_tmdb_media_id(title).and_then(|v| i64::try_from(v).ok());
    let imdb = title
        .strip_prefix("imdb:")
        .filter(|s| !s.is_empty())
        .or(catalog_imdb);
    let local = title.strip_prefix("local:").filter(|s| !s.is_empty());
    let uid = local.map(|s| {
        if s.starts_with("loc:") {
            s.to_owned()
        } else {
            format!("loc:{s}")
        }
    });
    [
        int(n as i64),
        opt_int(work_id.or_else(|| title.strip_prefix("work:")?.parse().ok())),
        opt_int(tmdb),
        int(i64::from(title.starts_with("movie:"))),
        opt_text(imdb),
        opt_text(local),
        opt_text(uid.as_deref()),
        opt_text(title.strip_prefix("adapter:")),
        opt_int(season),
        opt_int(episode),
        opt_text(crate::local::parse_local_show_id(title)),
    ]
}

// Turso's planner only binds `namespace` for an `IN (q.kind, ...)` predicate.
// Driving from a tiny 3-row kind list into `idx_entity_aliases_lookup` binds
// `(namespace, entity_kind, external_id, state)` directly for each probe.
pub(super) fn parental_page_sql(row_count: usize) -> String {
    format!(
        "WITH q(n,id,wid,ns,kind,ext,priority) AS (VALUES {})
        SELECT q.n, COALESCE(q.wid,json_extract(c.payload,'$.work_id'),
             (SELECT CASE WHEN MIN(a.work_id)=MAX(a.work_id) THEN MIN(a.work_id) END
              FROM (SELECT 'movie' AS kind UNION ALL SELECT 'tv' UNION ALL SELECT 'anime') k
              CROSS JOIN entity_aliases a INDEXED BY idx_entity_aliases_lookup
              WHERE (k.kind=q.kind OR (q.ns='imdb' AND k.kind='tv')) AND a.namespace=q.ns
                AND a.entity_kind=k.kind AND a.external_id=q.ext AND a.state='confirmed'
                AND a.span_json IS NULL)),
               json_extract(c.payload,'$.certification'), json_extract(c.payload,'$.ids.imdb')
        FROM q LEFT JOIN catalog_items c ON c.id=q.id
        ORDER BY q.n, q.priority",
        values_clause(row_count, 7)
    )
}

// Separate branches preserve the index probe on each identity. Driving `q` into
// `idx_entity_aliases_work` via `CROSS JOIN ... INDEXED BY` avoids Turso
// scanning `idx_entity_aliases_identity` and visiting `q` last.
pub(super) fn read_backing_sql(row_count: usize, only: Option<&str>) -> String {
    let mut sql = format!(
        "WITH q(n,wid,tmdb,movie,imdb,file,uid,item,s,e,lshow) AS (VALUES {})
        SELECT q.n,0,NULL,NULL,w.certification,NULL FROM q JOIN works w ON w.work_id=q.wid",
        values_clause(row_count, 11)
    );
    if only.is_none() {
        // A newly mapped work need not have a rating of its own. Probe
        // the catalog primary key for each confirmed whole-title alias.
        sql.push_str(
            " UNION ALL
            SELECT q.n,0,NULL,NULL,json_extract(c.payload,'$.certification'),NULL
            FROM q CROSS JOIN entity_aliases a INDEXED BY idx_entity_aliases_work ON a.work_id=q.wid
            JOIN (SELECT 'tmdb' AS ns,'movie' AS kind,'movie:' AS prefix
                  UNION ALL SELECT 'tmdb','tv','series:'
                  UNION ALL SELECT 'tmdb','tv','anime:'
                  UNION ALL SELECT 'tmdb','tv','tv:'
                  UNION ALL SELECT 'tmdb','tv','show:'
                  UNION ALL SELECT 'anilist','anime','al:'
                  UNION ALL SELECT 'anilist','anime','anilist:'
                  UNION ALL SELECT 'imdb','movie','imdb:'
                  UNION ALL SELECT 'imdb','tv','imdb:') p
              ON p.ns=a.namespace AND p.kind=a.entity_kind
            JOIN catalog_items c ON c.id=p.prefix || a.external_id
            WHERE a.state='confirmed' AND a.span_json IS NULL",
        );
    }
    // The folder's own rating. Only a live file is evidence of access.
    if only.is_none_or(|filter| filter == "local_files") {
        sql.push_str(
            " UNION ALL SELECT q.n,3,NULL,NULL,s.certification,NULL
            FROM q JOIN local_shows s ON s.show_id=q.lshow
            JOIN local_libraries l ON l.library_id=s.library_id AND l.status='online'",
        );
    }
    for (table, units, fk, source, columns, matches) in [
        (
            "local_files",
            "local_file_units",
            "file_id",
            "JOIN local_libraries l ON l.library_id=i.library_id AND l.status='online'",
            "1,i.library_id,NULL",
            &[
                "i.file_id=q.file",
                "i.uid=q.uid",
                "i.work_id=q.wid",
                "i.imdb_id=q.imdb",
                "i.tmdb_id=q.tmdb AND (i.media_kind='movie')=q.movie",
                "i.local_show_id=q.lshow",
            ][..],
        ),
        (
            "adapter_items",
            "adapter_item_units",
            "item_uid",
            "JOIN adapter_scopes a ON a.adapter_id=i.adapter_id AND a.status='ok'",
            "CASE WHEN q.s IS NOT NULL AND i.parent_upstream_id IS NULL AND NOT EXISTS
                (SELECT 1 FROM adapter_item_units u WHERE u.item_uid=i.item_uid)
                THEN 3 ELSE 2 END,i.adapter_id,i.library_keys_json",
            &[
                "i.item_uid=q.item",
                "i.work_id=q.wid",
                "i.imdb_id=q.imdb",
                "i.tmdb_id=q.tmdb AND (i.media_kind='movie')=q.movie",
            ][..],
        ),
    ] {
        if only.is_some_and(|filter| filter != table) {
            continue;
        }
        // Series metadata contributes a rating, never evidence that this
        // particular episode is available in the series' library.
        let series = if table == "adapter_items" {
            " OR (i.media_kind IN ('series','anime') AND i.parent_upstream_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM adapter_item_units u WHERE u.item_uid=i.item_uid))"
        } else {
            ""
        };
        for condition in matches {
            sql.push_str(&format!(" UNION ALL
                SELECT q.n,{columns},i.certification,w.certification
                FROM q JOIN {table} i ON {condition} {source}
                LEFT JOIN works w ON w.work_id=i.work_id
                WHERE i.missing_since IS NULL AND (q.s IS NULL OR EXISTS (
                    SELECT 1 FROM {units} u WHERE u.{fk}=i.{fk} AND u.season=q.s AND u.episode=q.e){series})"));
        }
    }
    sql.push_str(" ORDER BY 1,2,3,5 DESC");
    sql
}

impl VelvetDb {
    pub async fn work_certification(&self, work_id: i64) -> Result<Option<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT certification FROM works WHERE work_id=?1",
                [work_id],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(row.get(0)?),
            None => Ok(None),
        }
    }

    pub async fn set_work_certification(
        &self,
        work_id: i64,
        certification: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let value = certification.map(str::trim).filter(|s| !s.is_empty());
        Ok(conn
            .execute(
                "UPDATE works SET certification=?2 WHERE work_id=?1",
                (work_id, opt_text(value)),
            )
            .await?
            != 0)
    }

    pub async fn resolve_title_parental_evidence(
        &self,
        media_id: &str,
        work_id: Option<&str>,
    ) -> Result<TitleParentalEvidence> {
        let work_id = work_id
            .map(|raw| raw.strip_prefix("work:").unwrap_or(raw).parse::<i64>())
            .transpose()?;
        Ok(self
            .resolve_titles_parental_evidence_batch(&[(media_id, work_id)])
            .await?
            .remove(0))
    }

    /// Same order and length as the input, including duplicate ids. Two
    /// indexed statements per page, with a bound on SQL variables.
    pub async fn resolve_titles_parental_evidence_batch(
        &self,
        titles: &[(&str, Option<i64>)],
    ) -> Result<Vec<TitleParentalEvidence>> {
        if titles.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn().await?;
        let mut evidence = vec![TitleParentalEvidence::default(); titles.len()];
        for (page, output) in titles.chunks(100).zip(evidence.chunks_mut(100)) {
            self.parental_page(&conn, page, output).await?;
        }
        Ok(evidence)
    }

    async fn parental_page(
        &self,
        conn: &Connection,
        page: &[(&str, Option<i64>)],
        output: &mut [TitleParentalEvidence],
    ) -> Result<()> {
        let mut params = Vec::new();
        for (n, &(id, wid)) in page.iter().enumerate() {
            let (title, _, _) = title_and_unit(id);
            let key = canonical_history_key(title);
            let work = wid
                .or_else(|| title.strip_prefix("work:")?.parse().ok())
                .or_else(|| read(&self.cache.works).get(&key).map(|w| w.work_id));
            let show = key.strip_prefix("show:");
            let alias = if parse_tmdb_media_id(title).is_some() {
                Some((
                    "tmdb",
                    if title.starts_with("movie:") {
                        "movie"
                    } else {
                        "tv"
                    },
                    title.split_once(':').unwrap().1,
                ))
            } else if let Some(raw) = crate::anilist_raw(title) {
                Some(("anilist", "anime", raw))
            } else {
                title
                    .strip_prefix("imdb:")
                    .map(|raw| ("imdb", "movie", raw))
            };
            // Expand spellings in priority order. A simple equality join
            // keeps the catalog primary key usable for every probe.
            let mut add = |spelling: &str, priority| {
                params.extend([
                    int(n as i64),
                    text(spelling),
                    opt_int(work),
                    opt_text(alias.map(|a| a.0)),
                    opt_text(alias.map(|a| a.1)),
                    opt_text(alias.map(|a| a.2)),
                    int(priority),
                ]);
            };
            add(title, 0);
            if let Some(raw) = show {
                for (rank, spelling) in crate::show_progress_ids(raw).iter().enumerate() {
                    if title != spelling {
                        add(spelling, rank as i64 + 1);
                    }
                }
            }
        }
        let sql = parental_page_sql(params.len() / 7);
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        let mut metadata = vec![(None::<i64>, None::<String>); page.len()];
        while let Some(row) = rows.next().await? {
            let n = row.get::<i64>(0)? as usize;
            metadata[n].0 = metadata[n].0.or(row.get(1)?);
            if metadata[n].1.is_none() {
                metadata[n].1 = row.get(3)?;
            }
            record_certification(&mut output[n], row.get(2)?);
        }
        drop(rows);
        let mut params = Vec::new();
        for (n, &(id, _)) in page.iter().enumerate() {
            params.extend(inventory_params(
                n,
                id,
                metadata[n].0,
                metadata[n].1.as_deref(),
            ));
        }
        Self::read_backing(conn, params, output, None).await
    }

    /// Source-specific variants share the page query and only read the requested inventory.
    pub async fn local_backing_for_media_or_work(
        &self,
        media_id: &str,
        work_id: Option<i64>,
    ) -> Result<(Vec<String>, Option<String>)> {
        let out = self
            .inventory_backing(media_id, work_id, "local_files")
            .await?;
        Ok((out.local_libraries, out.certification))
    }

    pub async fn adapter_backing_for_media_or_work(
        &self,
        media_id: &str,
        work_id: Option<i64>,
    ) -> Result<(Vec<String>, Option<String>)> {
        let out = self
            .inventory_backing(media_id, work_id, "adapter_items")
            .await?;
        Ok((out.adapter_libraries, out.certification))
    }

    async fn inventory_backing(
        &self,
        media_id: &str,
        work_id: Option<i64>,
        table: &str,
    ) -> Result<TitleParentalEvidence> {
        let conn = self.lock_conn().await?;
        let mut output = [TitleParentalEvidence::default()];
        let params = Vec::from(inventory_params(0, media_id, work_id, None));
        Self::read_backing(&conn, params, &mut output, Some(table)).await?;
        let [out] = output;
        Ok(out)
    }

    async fn read_backing(
        conn: &Connection,
        params: Vec<crate::sqlite::Value>,
        output: &mut [TitleParentalEvidence],
        only: Option<&str>,
    ) -> Result<()> {
        let sql = read_backing_sql(output.len(), only);
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            let out = &mut output[row.get::<i64>(0)? as usize];
            if only.is_none() || row.get::<i64>(1)? != 0 {
                record_certification(out, row.get(4)?);
                record_certification(out, row.get(5)?);
            }
            match row.get::<i64>(1)? {
                1 => out.local_libraries.push(row.get(2)?),
                2 => {
                    let id: String = row.get(2)?;
                    let keys: Vec<String> = serde_json::from_str(&row.get::<String>(3)?)?;
                    for key in keys {
                        out.adapter_libraries.push(format!("{id}/{key}"));
                    }
                    out.adapter_libraries.push(id);
                }
                _ => {}
            }
        }
        for out in output {
            out.certifications.sort_unstable();
            out.certifications.dedup();
            out.local_libraries.dedup();
            out.adapter_libraries.sort_unstable();
            out.adapter_libraries.dedup();
        }
        Ok(())
    }
}
