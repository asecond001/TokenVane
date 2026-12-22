//! Ingestion cursors, usage event batches, session titles and hourly/daily rollups.

use super::*;

impl Storage {
    pub fn get_cursor(&self, source_path: &str) -> CoreResult<Option<IngestionCursor>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT source_path, provider_id, file_identity, byte_offset, last_line_hash, updated_at_ms
                FROM ingestion_cursors
                WHERE source_path = ?1
                "#,
            )?;
            stmt.query_row(params![source_path], |row| {
                Ok(IngestionCursor {
                    source_path: row.get(0)?,
                    provider_id: row.get(1)?,
                    file_identity: row.get(2)?,
                    byte_offset: row.get::<_, i64>(3)?.max(0) as u64,
                    last_line_hash: row.get(4)?,
                    updated_at_ms: row.get(5)?,
                })
            })
            .optional()
            .map_err(CoreError::from)
        })
    }

    pub fn list_cursors(&self) -> CoreResult<Vec<IngestionCursor>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT source_path, provider_id, file_identity, byte_offset, last_line_hash, updated_at_ms
                FROM ingestion_cursors
                ORDER BY updated_at_ms DESC
                "#,
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(IngestionCursor {
                    source_path: row.get(0)?,
                    provider_id: row.get(1)?,
                    file_identity: row.get(2)?,
                    byte_offset: row.get::<_, i64>(3)?.max(0) as u64,
                    last_line_hash: row.get(4)?,
                    updated_at_ms: row.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn get_cursor_with_resume_meta(
        &self,
        source_path: &str,
    ) -> CoreResult<Option<(IngestionCursor, CursorResumeMeta)>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT source_path, provider_id, file_identity, byte_offset, last_line_hash,
                       updated_at_ms, file_len, mtime_ns, created_ns, resume_state_json
                FROM ingestion_cursors
                WHERE source_path = ?1
                "#,
            )?;
            stmt.query_row(params![source_path], |row| {
                let cursor = IngestionCursor {
                    source_path: row.get(0)?,
                    provider_id: row.get(1)?,
                    file_identity: row.get(2)?,
                    byte_offset: row.get::<_, i64>(3)?.max(0) as u64,
                    last_line_hash: row.get(4)?,
                    updated_at_ms: row.get(5)?,
                };
                let meta = CursorResumeMeta {
                    file_len: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
                    mtime_ns: row
                        .get::<_, Option<String>>(7)?
                        .and_then(|s| s.parse::<u128>().ok()),
                    created_ns: row
                        .get::<_, Option<String>>(8)?
                        .and_then(|s| s.parse::<u128>().ok()),
                    resume_state_json: row.get(9)?,
                };
                Ok((cursor, meta))
            })
            .optional()
            .map_err(CoreError::from)
        })
    }

    pub fn list_cursors_with_resume_meta(
        &self,
    ) -> CoreResult<Vec<(IngestionCursor, CursorResumeMeta)>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT source_path, provider_id, file_identity, byte_offset, last_line_hash,
                       updated_at_ms, file_len, mtime_ns, created_ns, resume_state_json
                FROM ingestion_cursors
                ORDER BY updated_at_ms DESC
                "#,
            )?;
            let rows = stmt.query_map([], |row| {
                let cursor = IngestionCursor {
                    source_path: row.get(0)?,
                    provider_id: row.get(1)?,
                    file_identity: row.get(2)?,
                    byte_offset: row.get::<_, i64>(3)?.max(0) as u64,
                    last_line_hash: row.get(4)?,
                    updated_at_ms: row.get(5)?,
                };
                let meta = CursorResumeMeta {
                    file_len: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
                    mtime_ns: row
                        .get::<_, Option<String>>(7)?
                        .and_then(|s| s.parse::<u128>().ok()),
                    created_ns: row
                        .get::<_, Option<String>>(8)?
                        .and_then(|s| s.parse::<u128>().ok()),
                    resume_state_json: row.get(9)?,
                };
                Ok((cursor, meta))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn upsert_cursor(&self, cursor: &IngestionCursor) -> CoreResult<()> {
        self.with_conn(|conn| upsert_cursor_conn(conn, cursor, None))
    }

    pub fn upsert_cursor_with_resume_meta(
        &self,
        cursor: &IngestionCursor,
        resume_meta: &CursorResumeMeta,
    ) -> CoreResult<()> {
        self.with_conn(|conn| upsert_cursor_conn(conn, cursor, Some(resume_meta)))
    }

    /// Fast existence check avoiding full-table loads when checking provider activity.
    pub fn has_provider_activity(&self, provider_id: &str) -> CoreResult<bool> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT EXISTS(SELECT 1 FROM ingestion_cursors WHERE provider_id = ?1 LIMIT 1)
                    OR EXISTS(SELECT 1 FROM observed_rate_limits WHERE provider_id = ?1 LIMIT 1)
                    OR EXISTS(SELECT 1 FROM subscription_plans WHERE provider_id = ?1 AND is_user_configured = 1 LIMIT 1)
                "#,
            )?;
            stmt.query_row(params![provider_id], |r| r.get(0))
                .map_err(CoreError::from)
        })
    }

    /// Atomically insert deduplicated usage events, fold newly-inserted rows into
    /// hourly & daily rollups, optionally persist an ingestion cursor, and update
    /// any freshly observed official rate limit snapshots.
    pub fn ingest_events_with_cursor(
        &self,
        events: &[NormalizedUsageEvent],
        cursor: Option<&IngestionCursor>,
        rate_limits: &[ObservedRateLimitWindow],
    ) -> CoreResult<IngestOutcome> {
        self.ingest_events_with_cursor_and_titles(events, cursor, rate_limits, &[])
    }

    /// Atomically ingest events (upgrading streamed partial chunks when final usage increases),
    /// fold deltas into rollups, persist cursor, rate limits, and sanitized session titles.
    pub fn ingest_events_with_cursor_and_titles(
        &self,
        events: &[NormalizedUsageEvent],
        cursor: Option<&IngestionCursor>,
        rate_limits: &[ObservedRateLimitWindow],
        session_titles: &[SessionTitleRecord],
    ) -> CoreResult<IngestOutcome> {
        self.ingest_events_with_cursor_meta_and_titles(
            events,
            cursor,
            None,
            rate_limits,
            session_titles,
        )
    }

    /// Atomically ingest events with optional persisted cursor stat + resume checkpoint.
    pub fn ingest_events_with_cursor_meta_and_titles(
        &self,
        events: &[NormalizedUsageEvent],
        cursor: Option<&IngestionCursor>,
        resume_meta: Option<&CursorResumeMeta>,
        rate_limits: &[ObservedRateLimitWindow],
        session_titles: &[SessionTitleRecord],
    ) -> CoreResult<IngestOutcome> {
        self.with_conn_mut(|conn| {
            let now_ms = Utc::now().timestamp_millis();
            let pricing_index = if events.is_empty() {
                None
            } else {
                Some(self.cached_pricing_index(conn)?)
            };
            let local_dev_id = if events.iter().any(|e| e.device_id.is_empty()) {
                Some(self.cached_local_device(conn)?.device_id)
            } else {
                None
            };

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut inserted = 0usize;
            let mut hourly_deltas: HashMap<(String, String, String, i64), RollupDelta> =
                HashMap::new();
            let mut daily_deltas: HashMap<(String, String, String, i64), RollupDelta> =
                HashMap::new();
            let mut recompute_hourly_buckets: BTreeSet<(String, String, String, i64)> =
                BTreeSet::new();
            let mut recompute_daily_buckets: BTreeSet<(String, String, String, i64)> =
                BTreeSet::new();
            let mut touched_providers: HashMap<String, ()> = HashMap::new();

            {
                let mut insert_stmt = tx.prepare_cached(
                    r#"
                    INSERT OR IGNORE INTO usage_events (
                        event_id, device_id, provider_id, session_id, project_label,
                        model_id, timestamp_ms, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        observable_only, duration_ms, ttft_ms, output_tps,
                        estimated_cost_micro_usd, cache_saved_micro_usd
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5,
                        ?6, ?7, ?8, ?9,
                        ?10, ?11, ?12,
                        ?13, ?14, ?15, ?16,
                        ?17, ?18
                    )
                    "#,
                )?;
                let mut select_existing_stmt = tx.prepare_cached(
                    r#"
                    SELECT device_id, provider_id, model_id, timestamp_ms,
                           input_tokens, output_tokens, cache_read_tokens,
                           cache_write_tokens, reasoning_tokens, duration_ms
                    FROM usage_events
                    WHERE event_id = ?1
                    "#,
                )?;
                let mut update_existing_stmt = tx.prepare_cached(
                    r#"
                    UPDATE usage_events
                    SET model_id = ?2,
                        timestamp_ms = ?3,
                        input_tokens = ?4,
                        output_tokens = ?5,
                        cache_read_tokens = ?6,
                        cache_write_tokens = ?7,
                        reasoning_tokens = ?8,
                        observable_only = ?9,
                        duration_ms = ?10,
                        ttft_ms = ?11,
                        output_tps = ?12,
                        estimated_cost_micro_usd = ?13,
                        cache_saved_micro_usd = ?14
                    WHERE event_id = ?1
                    "#,
                )?;

                for raw in events {
                    let mut ev = raw.clone();
                    ev.model_id = canonical_model_id(&ev.model_id);
                    if ev.device_id.is_empty() {
                        if let Some(ref dev_id) = local_dev_id {
                            ev.device_id = dev_id.clone();
                        }
                    }
                    if !is_valid_tps_sample(
                        ev.output_tokens + ev.reasoning_tokens,
                        ev.duration_ms,
                        ev.output_tps,
                    ) {
                        ev.output_tps = None;
                    }
                    if ev.estimated_cost_micro_usd == 0 && !ev.observable_only {
                        if let Some(ref index) = pricing_index {
                            apply_pricing_to_event_indexed(&mut ev, index)?;
                        }
                    }

                    let changed = insert_stmt.execute(params![
                        ev.event_id,
                        ev.device_id,
                        ev.provider_id,
                        ev.session_id,
                        ev.project_label,
                        ev.model_id,
                        ev.timestamp_ms,
                        ev.input_tokens,
                        ev.output_tokens,
                        ev.cache_read_tokens,
                        ev.cache_write_tokens,
                        ev.reasoning_tokens,
                        i64::from(ev.observable_only),
                        ev.duration_ms,
                        ev.ttft_ms,
                        ev.output_tps,
                        ev.estimated_cost_micro_usd,
                        ev.cache_saved_micro_usd,
                    ])?;

                    if changed == 1 {
                        inserted += 1;
                        touched_providers.insert(ev.provider_id.clone(), ());

                        let hour_bucket = ev.timestamp_ms.div_euclid(HOUR_MS) * HOUR_MS;
                        hourly_deltas
                            .entry((
                                ev.device_id.clone(),
                                ev.provider_id.clone(),
                                ev.model_id.clone(),
                                hour_bucket,
                            ))
                            .or_default()
                            .add_event(&ev);

                        let day_bucket = ev.timestamp_ms.div_euclid(DAY_MS) * DAY_MS;
                        daily_deltas
                            .entry((
                                ev.device_id.clone(),
                                ev.provider_id.clone(),
                                ev.model_id.clone(),
                                day_bucket,
                            ))
                            .or_default()
                            .add_event(&ev);
                    } else if let Some((
                        old_dev,
                        old_pid,
                        old_model,
                        old_ts,
                        old_in,
                        old_out,
                        old_cr,
                        old_cw,
                        old_reas,
                        old_dur,
                    )) = select_existing_stmt
                        .query_row(params![ev.event_id], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, i64>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, i64>(8)?,
                                r.get::<_, Option<i64>>(9)?,
                            ))
                        })
                        .optional()?
                    {
                        let old_total = old_in + old_out + old_cr + old_cw + old_reas;
                        let new_total = ev.input_tokens
                            + ev.output_tokens
                            + ev.cache_read_tokens
                            + ev.cache_write_tokens
                            + ev.reasoning_tokens;
                        let model_upgraded = (old_model == "codex-unknown"
                            && ev.model_id != "codex-unknown"
                            && !ev.model_id.trim().is_empty())
                            || (old_pid == provider_ids::ANTIGRAVITY
                                && old_model != ev.model_id
                                && !ev.model_id.trim().is_empty());
                        let should_upgrade = new_total > old_total
                            || model_upgraded
                            || (new_total == old_total && ev.output_tokens > old_out)
                            || (new_total == old_total
                                && ev.duration_ms.is_some()
                                && ev.duration_ms.unwrap_or(0) > old_dur.unwrap_or(0));

                        if should_upgrade {
                            if !ev.observable_only {
                                if let Some(ref index) = pricing_index {
                                    apply_pricing_to_event_indexed(&mut ev, index)?;
                                }
                            }
                            update_existing_stmt.execute(params![
                                ev.event_id,
                                ev.model_id,
                                ev.timestamp_ms,
                                ev.input_tokens,
                                ev.output_tokens,
                                ev.cache_read_tokens,
                                ev.cache_write_tokens,
                                ev.reasoning_tokens,
                                i64::from(ev.observable_only),
                                ev.duration_ms,
                                ev.ttft_ms,
                                ev.output_tps,
                                ev.estimated_cost_micro_usd,
                                ev.cache_saved_micro_usd,
                            ])?;
                            touched_providers.insert(ev.provider_id.clone(), ());

                            recompute_hourly_buckets.insert((
                                old_dev.clone(),
                                old_pid.clone(),
                                old_model.clone(),
                                old_ts.div_euclid(HOUR_MS) * HOUR_MS,
                            ));
                            recompute_hourly_buckets.insert((
                                ev.device_id.clone(),
                                ev.provider_id.clone(),
                                ev.model_id.clone(),
                                ev.timestamp_ms.div_euclid(HOUR_MS) * HOUR_MS,
                            ));
                            recompute_daily_buckets.insert((
                                old_dev,
                                old_pid,
                                old_model,
                                old_ts.div_euclid(DAY_MS) * DAY_MS,
                            ));
                            recompute_daily_buckets.insert((
                                ev.device_id.clone(),
                                ev.provider_id.clone(),
                                ev.model_id.clone(),
                                ev.timestamp_ms.div_euclid(DAY_MS) * DAY_MS,
                            ));
                        }
                    }
                }
            }

            if !hourly_deltas.is_empty() {
                upsert_rollup_table(&tx, "usage_hourly_rollups", &hourly_deltas, now_ms)?;
            }
            if !daily_deltas.is_empty() {
                upsert_rollup_table(&tx, "usage_daily_rollups", &daily_deltas, now_ms)?;
            }
            for (dev_id, pid, model_id, bucket_start) in &recompute_hourly_buckets {
                recompute_single_rollup_bucket(
                    &tx,
                    "usage_hourly_rollups",
                    HOUR_MS,
                    dev_id,
                    pid,
                    model_id,
                    *bucket_start,
                    now_ms,
                )?;
            }
            for (dev_id, pid, model_id, bucket_start) in &recompute_daily_buckets {
                recompute_single_rollup_bucket(
                    &tx,
                    "usage_daily_rollups",
                    DAY_MS,
                    dev_id,
                    pid,
                    model_id,
                    *bucket_start,
                    now_ms,
                )?;
            }

            if !session_titles.is_empty() {
                upsert_session_titles_conn(&tx, session_titles)?;
            }

            if let Some(cur) = cursor {
                upsert_cursor_conn(&tx, cur, resume_meta)?;
                touched_providers.insert(cur.provider_id.clone(), ());
            }

            let mut rate_limit_providers: BTreeSet<String> = BTreeSet::new();
            if !rate_limits.is_empty() {
                for obs in rate_limits {
                    rate_limit_providers.insert(obs.provider_id.clone());
                    upsert_rate_limit_conn(&tx, obs)?;
                }
            }

            if touched_providers.contains_key(provider_ids::ANTIGRAVITY) {
                rate_limit_providers.insert(provider_ids::ANTIGRAVITY.to_string());
            }

            for pid in &rate_limit_providers {
                sync_auto_subscription_for_provider_conn(&tx, pid, now_ms)?;
            }
            if !rate_limits.is_empty()
                && rate_limit_providers.iter().any(|p| is_matched_by_cycle(p))
            {
                refresh_inferred_account_links(&tx, now_ms)?;
            }

            if !touched_providers.is_empty() {
                let mut sync_stmt = tx.prepare_cached(
                    r#"
                    UPDATE provider_configs
                    SET last_sync_at_ms = ?2, last_error = NULL, updated_at_ms = ?2
                    WHERE provider_id = ?1
                    "#,
                )?;
                for provider_id in touched_providers.keys() {
                    sync_stmt.execute(params![provider_id, now_ms])?;
                }
            }

            tx.commit()?;
            self.note_events_inserted(inserted);
            Ok(IngestOutcome {
                received: events.len(),
                inserted,
                deduplicated: events.len().saturating_sub(inserted),
            })
        })
    }

    /// Advance the cached `usage_events` row count after a committed ingest batch.
    fn note_events_inserted(&self, inserted: usize) {
        if inserted == 0 {
            return;
        }
        if let Ok(mut cache) = self.event_count.lock() {
            cache.epoch = cache.epoch.wrapping_add(1);
            if let Some(count) = cache.count.as_mut() {
                *count += inserted as i64;
            }
        }
    }

    /// Total `usage_events` rows, served from an in-process cache so frequent
    /// tray refreshes avoid a full-table `COUNT(*)`.
    ///
    /// The cache is only seeded when no ingest commit happened while the count
    /// query ran (epoch check), so a stale snapshot is never persisted.
    pub(crate) fn total_event_count(&self, conn: &Connection) -> CoreResult<i64> {
        let epoch_before = {
            let cache = self
                .event_count
                .lock()
                .map_err(|_| CoreError::Validation("Event count cache poisoned".to_string()))?;
            if let Some(count) = cache.count {
                return Ok(count);
            }
            cache.epoch
        };
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM usage_events", [], |r| r.get(0))?;
        if let Ok(mut cache) = self.event_count.lock() {
            if cache.epoch == epoch_before {
                cache.count = Some(count);
            }
        }
        Ok(count)
    }

    pub fn upsert_session_titles(&self, session_titles: &[SessionTitleRecord]) -> CoreResult<usize> {
        if session_titles.is_empty() {
            return Ok(0);
        }
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let count = upsert_session_titles_conn(&tx, session_titles)?;
            tx.commit()?;
            Ok(count)
        })
    }
}

pub(super) fn upsert_cursor_conn(
    conn: &Connection,
    cursor: &IngestionCursor,
    resume_meta: Option<&CursorResumeMeta>,
) -> CoreResult<()> {
    if let Some(meta) = resume_meta {
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO ingestion_cursors
                (source_path, provider_id, file_identity, byte_offset, last_line_hash,
                 updated_at_ms, file_len, mtime_ns, created_ns, resume_state_json)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(source_path) DO UPDATE SET
                provider_id = excluded.provider_id,
                file_identity = excluded.file_identity,
                byte_offset = excluded.byte_offset,
                last_line_hash = excluded.last_line_hash,
                updated_at_ms = excluded.updated_at_ms,
                file_len = excluded.file_len,
                mtime_ns = excluded.mtime_ns,
                created_ns = excluded.created_ns,
                resume_state_json = excluded.resume_state_json
            "#,
        )?;
        let mtime_str = meta.mtime_ns.map(|v| v.to_string());
        let created_str = meta.created_ns.map(|v| v.to_string());
        stmt.execute(params![
            cursor.source_path,
            cursor.provider_id,
            cursor.file_identity,
            cursor.byte_offset as i64,
            cursor.last_line_hash,
            cursor.updated_at_ms,
            meta.file_len.map(|v| v as i64),
            mtime_str,
            created_str,
            meta.resume_state_json,
        ])?;
    } else {
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO ingestion_cursors
                (source_path, provider_id, file_identity, byte_offset, last_line_hash, updated_at_ms)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(source_path) DO UPDATE SET
                provider_id = excluded.provider_id,
                file_identity = excluded.file_identity,
                byte_offset = excluded.byte_offset,
                last_line_hash = excluded.last_line_hash,
                updated_at_ms = excluded.updated_at_ms,
                file_len = NULL,
                mtime_ns = NULL,
                created_ns = NULL,
                resume_state_json = NULL
            "#,
        )?;
        stmt.execute(params![
            cursor.source_path,
            cursor.provider_id,
            cursor.file_identity,
            cursor.byte_offset as i64,
            cursor.last_line_hash,
            cursor.updated_at_ms,
        ])?;
    }
    Ok(())
}

pub(super) fn upsert_rollup_table(
    conn: &Connection,
    table_name: &str,
    deltas: &HashMap<(String, String, String, i64), RollupDelta>,
    updated_at_ms: i64,
) -> CoreResult<()> {
    let sql = format!(
        r#"
        INSERT INTO {table_name} (
            device_id, provider_id, model_id, bucket_start_ms,
            request_count, observable_step_count, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, reasoning_tokens,
            estimated_cost_micro_usd, cache_saved_micro_usd,
            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
        ) VALUES (
            ?1, ?2, ?3, ?4,
            ?5, ?6, ?7, ?8,
            ?9, ?10, ?11,
            ?12, ?13,
            ?14, ?15, ?16, ?17, ?18
        )
        ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
            request_count = {table_name}.request_count + excluded.request_count,
            observable_step_count = {table_name}.observable_step_count + excluded.observable_step_count,
            input_tokens = {table_name}.input_tokens + excluded.input_tokens,
            output_tokens = {table_name}.output_tokens + excluded.output_tokens,
            cache_read_tokens = {table_name}.cache_read_tokens + excluded.cache_read_tokens,
            cache_write_tokens = {table_name}.cache_write_tokens + excluded.cache_write_tokens,
            reasoning_tokens = {table_name}.reasoning_tokens + excluded.reasoning_tokens,
            estimated_cost_micro_usd = {table_name}.estimated_cost_micro_usd + excluded.estimated_cost_micro_usd,
            cache_saved_micro_usd = {table_name}.cache_saved_micro_usd + excluded.cache_saved_micro_usd,
            total_duration_ms = {table_name}.total_duration_ms + excluded.total_duration_ms,
            tps_sample_count = {table_name}.tps_sample_count + excluded.tps_sample_count,
            tps_sum = {table_name}.tps_sum + excluded.tps_sum,
            max_output_tps = MAX({table_name}.max_output_tps, excluded.max_output_tps),
            updated_at_ms = excluded.updated_at_ms
        "#
    );

    let mut stmt = conn.prepare_cached(&sql)?;
    let mut tomb_stmt = if table_name == "usage_hourly_rollups" {
        Some(conn.prepare_cached(
            "DELETE FROM local_rollup_tombstones WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4",
        )?)
    } else {
        None
    };
    for ((device_id, provider_id, model_id, bucket_start_ms), d) in deltas {
        stmt.execute(params![
            device_id,
            provider_id,
            model_id,
            bucket_start_ms,
            d.request_count,
            d.observable_step_count,
            d.input_tokens,
            d.output_tokens,
            d.cache_read_tokens,
            d.cache_write_tokens,
            d.reasoning_tokens,
            d.estimated_cost_micro_usd,
            d.cache_saved_micro_usd,
            d.total_duration_ms,
            d.tps_sample_count,
            d.tps_sum,
            d.max_output_tps,
            updated_at_ms,
        ])?;
        if let Some(ref mut del_stmt) = tomb_stmt {
            del_stmt.execute(params![device_id, provider_id, model_id, bucket_start_ms])?;
        }
    }
    Ok(())
}

pub(crate) fn rebuild_local_rollups_conn(conn: &Connection, updated_at_ms: i64) -> CoreResult<()> {
    conn.execute(
        "DELETE FROM usage_hourly_rollups WHERE device_id IN (SELECT DISTINCT device_id FROM usage_events)",
        [],
    )?;
    conn.execute(
        "DELETE FROM usage_daily_rollups WHERE device_id IN (SELECT DISTINCT device_id FROM usage_events)",
        [],
    )?;

    rebuild_rollup_from_events(conn, "usage_hourly_rollups", HOUR_MS, updated_at_ms)?;
    // Derive daily rollups from freshly rebuilt hourly rollups (far fewer rows than usage_events).
    conn.execute(
        r#"
        INSERT INTO usage_daily_rollups (
            device_id, provider_id, model_id, bucket_start_ms,
            request_count, observable_step_count, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, reasoning_tokens,
            estimated_cost_micro_usd, cache_saved_micro_usd,
            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
        )
        SELECT
            device_id,
            provider_id,
            model_id,
            (bucket_start_ms / ?1) * ?1 AS day_bucket_start_ms,
            SUM(request_count),
            SUM(observable_step_count),
            SUM(input_tokens),
            SUM(output_tokens),
            SUM(cache_read_tokens),
            SUM(cache_write_tokens),
            SUM(reasoning_tokens),
            SUM(estimated_cost_micro_usd),
            SUM(cache_saved_micro_usd),
            SUM(total_duration_ms),
            SUM(tps_sample_count),
            SUM(tps_sum),
            MAX(max_output_tps),
            ?2
        FROM usage_hourly_rollups
        WHERE device_id IN (SELECT DISTINCT device_id FROM usage_events)
        GROUP BY device_id, provider_id, model_id, (bucket_start_ms / ?1) * ?1
        "#,
        params![DAY_MS, updated_at_ms],
    )?;

    // Earlier schema migrations (v16/v19/v20) rebuild rollups before v21 creates
    // `local_rollup_tombstones` and the `sync_state` replacement columns.
    let has_tombstones: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'local_rollup_tombstones')",
        [],
        |r| r.get(0),
    )?;
    if has_tombstones {
        conn.execute("DELETE FROM local_rollup_tombstones", [])?;
        conn.execute(
            r#"
            UPDATE sync_state
            SET full_rollup_push_state = 1,
                full_rollup_push_epoch = full_rollup_push_epoch + 1,
                updated_at_ms = ?1
            WHERE id = 1 AND last_push_watermark_ms > 0
            "#,
            params![updated_at_ms],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn recompute_single_rollup_bucket(
    conn: &Connection,
    table_name: &str,
    bucket_ms: i64,
    device_id: &str,
    provider_id: &str,
    model_id: &str,
    bucket_start_ms: i64,
    updated_at_ms: i64,
) -> CoreResult<()> {
    let (delete_sql, insert_sql) = match table_name {
        "usage_hourly_rollups" => (
            "DELETE FROM usage_hourly_rollups WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4",
            r#"
            INSERT INTO usage_hourly_rollups (
                device_id, provider_id, model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT
                device_id,
                provider_id,
                model_id,
                ?4 AS bucket_start_ms,
                COUNT(*) AS request_count,
                SUM(observable_only) AS observable_step_count,
                SUM(input_tokens),
                SUM(output_tokens),
                SUM(cache_read_tokens),
                SUM(cache_write_tokens),
                SUM(reasoning_tokens),
                SUM(estimated_cost_micro_usd),
                SUM(cache_saved_micro_usd),
                SUM(COALESCE(CASE WHEN duration_ms > 0 THEN duration_ms ELSE 0 END, 0)),
                SUM(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN 1 ELSE 0 END),
                SUM(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN output_tps ELSE 0.0 END),
                MAX(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN output_tps ELSE 0.0 END),
                ?6
            FROM usage_events
            WHERE device_id = ?1
              AND provider_id = ?2
              AND model_id = ?3
              AND timestamp_ms >= ?4
              AND timestamp_ms < ?5
            GROUP BY device_id, provider_id, model_id
            "#,
        ),
        _ => (
            "DELETE FROM usage_daily_rollups WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4",
            r#"
            INSERT INTO usage_daily_rollups (
                device_id, provider_id, model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT
                device_id,
                provider_id,
                model_id,
                ?4 AS bucket_start_ms,
                COUNT(*) AS request_count,
                SUM(observable_only) AS observable_step_count,
                SUM(input_tokens),
                SUM(output_tokens),
                SUM(cache_read_tokens),
                SUM(cache_write_tokens),
                SUM(reasoning_tokens),
                SUM(estimated_cost_micro_usd),
                SUM(cache_saved_micro_usd),
                SUM(COALESCE(CASE WHEN duration_ms > 0 THEN duration_ms ELSE 0 END, 0)),
                SUM(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN 1 ELSE 0 END),
                SUM(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN output_tps ELSE 0.0 END),
                MAX(CASE WHEN output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?7 AND duration_ms IS NOT NULL AND duration_ms >= ?8 AND (output_tokens + reasoning_tokens) >= ?9 THEN output_tps ELSE 0.0 END),
                ?6
            FROM usage_events
            WHERE device_id = ?1
              AND provider_id = ?2
              AND model_id = ?3
              AND timestamp_ms >= ?4
              AND timestamp_ms < ?5
            GROUP BY device_id, provider_id, model_id
            "#,
        ),
    };
    let removed = conn.prepare_cached(delete_sql)?.execute(params![
        device_id,
        provider_id,
        model_id,
        bucket_start_ms
    ])?;
    let reinserted = conn.prepare_cached(insert_sql)?.execute(params![
        device_id,
        provider_id,
        model_id,
        bucket_start_ms,
        bucket_start_ms.saturating_add(bucket_ms),
        updated_at_ms,
        MAX_VALID_OUTPUT_TPS,
        MIN_VALID_TPS_DURATION_MS,
        MIN_VALID_TPS_OUTPUT_TOKENS,
    ])?;
    if table_name == "usage_hourly_rollups" {
        if removed > 0 && reinserted == 0 {
            conn.prepare_cached(
                r#"
                INSERT INTO local_rollup_tombstones (
                    device_id, provider_id, model_id, bucket_start_ms, deleted_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5)
                ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
                    deleted_at_ms = MAX(local_rollup_tombstones.deleted_at_ms, excluded.deleted_at_ms)
                "#,
            )?
            .execute(params![
                device_id,
                provider_id,
                model_id,
                bucket_start_ms,
                updated_at_ms,
            ])?;
        } else if reinserted > 0 {
            conn.prepare_cached(
                "DELETE FROM local_rollup_tombstones WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4",
            )?
            .execute(params![device_id, provider_id, model_id, bucket_start_ms])?;
        }
    }
    Ok(())
}

pub(crate) fn rebuild_rollup_from_events(
    conn: &Connection,
    table_name: &str,
    bucket_ms: i64,
    updated_at_ms: i64,
) -> CoreResult<()> {
    // Integer floor division for positive Unix timestamps: (timestamp_ms / bucket_ms) * bucket_ms.
    let sql = format!(
        r#"
        INSERT INTO {table_name} (
            device_id, provider_id, model_id, bucket_start_ms,
            request_count, observable_step_count, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, reasoning_tokens,
            estimated_cost_micro_usd, cache_saved_micro_usd,
            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
        )
        SELECT
            device_id,
            provider_id,
            model_id,
            (timestamp_ms / ?1) * ?1 AS bucket_start_ms,
            COUNT(*) AS request_count,
            SUM(observable_only) AS observable_step_count,
            SUM(input_tokens),
            SUM(output_tokens),
            SUM(cache_read_tokens),
            SUM(cache_write_tokens),
            SUM(reasoning_tokens),
            SUM(estimated_cost_micro_usd),
            SUM(cache_saved_micro_usd),
            SUM(COALESCE(CASE WHEN duration_ms > 0 THEN duration_ms ELSE 0 END, 0)),
            SUM(CASE WHEN {tps_cond} THEN 1 ELSE 0 END),
            SUM(CASE WHEN {tps_cond} THEN output_tps ELSE 0.0 END),
            MAX(CASE WHEN {tps_cond} THEN output_tps ELSE 0.0 END),
            ?2
        FROM usage_events
        GROUP BY device_id, provider_id, model_id, (timestamp_ms / ?1) * ?1
        "#,
        tps_cond = "output_tps IS NOT NULL AND output_tps > 0.0 AND output_tps <= ?3 AND duration_ms IS NOT NULL AND duration_ms >= ?4 AND (output_tokens + reasoning_tokens) >= ?5"
    );
    conn.execute(
        &sql,
        params![
            bucket_ms,
            updated_at_ms,
            MAX_VALID_OUTPUT_TPS,
            MIN_VALID_TPS_DURATION_MS,
            MIN_VALID_TPS_OUTPUT_TOKENS,
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_session_titles_conn(
    conn: &Connection,
    session_titles: &[SessionTitleRecord],
) -> CoreResult<usize> {
    if session_titles.is_empty() {
        return Ok(0);
    }
    let rank_of = |column: &str| {
        let ranks: String = SESSION_TITLE_SOURCES
            .iter()
            .enumerate()
            .map(|(rank, source)| format!(" WHEN '{source}' THEN {rank}"))
            .collect();
        format!("CASE {column}{ranks} ELSE 0 END")
    };
    let mut stmt = conn.prepare_cached(&format!(
        r#"
        INSERT INTO session_titles (session_key, provider_id, title, source, updated_at_ms)
        VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(session_key) DO UPDATE SET
            title = excluded.title,
            source = excluded.source,
            updated_at_ms = excluded.updated_at_ms
        WHERE {new_rank} > {old_rank}
           OR (excluded.source = session_titles.source AND CASE
                WHEN {new_rank} >= {first_name_rank}
                THEN excluded.updated_at_ms >= session_titles.updated_at_ms
                ELSE excluded.updated_at_ms < session_titles.updated_at_ms
                     OR LENGTH(TRIM(session_titles.title)) = 0
               END)
        "#,
        new_rank = rank_of("excluded.source"),
        old_rank = rank_of("session_titles.source"),
        first_name_rank = session_title_rank("generated"),
    ))?;
    let mut affected = 0usize;
    for rec in session_titles {
        let source = SESSION_TITLE_SOURCES[session_title_rank(&rec.source)];
        let clean_title = sanitize_session_title(&rec.title).or_else(|| {
            if source == "background" {
                Some("后台会话".to_string())
            } else {
                None
            }
        });
        if let Some(title) = clean_title {
            affected += stmt.execute(params![
                rec.session_key,
                rec.provider_id,
                title,
                source,
                rec.updated_at_ms,
            ])?;
        }
    }
    Ok(affected)
}
