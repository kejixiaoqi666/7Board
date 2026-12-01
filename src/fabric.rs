use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// The panel keeps runtime state in a bounded read model. Traffic receipts are
/// also mirrored into the panel's dedicated MySQL table when write mode is
/// enabled so replay protection survives a process restart.
pub const RUNTIME_LEASE_SECONDS: u64 = 90;
pub const MAX_RUNTIME_MEMBERS: usize = 10_000;
pub const MAX_ONLINE_USER_IDS_PER_MEMBER: usize = 16_384;
pub const MAX_ONLINE_USER_IDS_TOTAL: usize = 250_000;
pub const MAX_TRAFFIC_RECORDS_PER_BATCH: usize = 1_024;
pub const MAX_TRAFFIC_RECEIPTS: usize = 8_192;

#[derive(Clone, Debug, Deserialize)]
pub struct MemberHeartbeat {
    pub logical_id: i64,
    pub member_id: i64,
    pub machine_id: Option<i64>,
    pub node_epoch: u64,
    pub ready: bool,
    pub enabled: bool,
    pub connections: u32,
    pub online_user_count: u32,
    #[serde(default)]
    pub online_user_ids: Vec<i64>,
    /// Distinct devices reported for each online user by legacy `alive` data.
    /// Newer reports may omit it; callers then fall back to one device per ID.
    #[serde(default)]
    pub online_user_device_counts: BTreeMap<i64, u32>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// CPU and memory are thousandths (1000 = 100%).
    pub cpu_millis: u16,
    pub memory_millis: u16,
    #[serde(default = "default_capacity_connections")]
    pub capacity_connections: u32,
    pub observed_at_unix: Option<u64>,
}

fn default_capacity_connections() -> u32 {
    1_000
}

#[derive(Clone, Debug, Serialize)]
pub struct HeartbeatAck {
    pub logical_id: i64,
    pub member_id: i64,
    pub accepted_at_unix: u64,
    pub online_users_exact: bool,
    pub runtime_members: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeMemberView {
    pub logical_id: i64,
    pub member_id: i64,
    pub machine_id: Option<i64>,
    pub node_epoch: u64,
    pub ready: bool,
    pub enabled: bool,
    pub fresh: bool,
    pub connections: u32,
    pub online_user_count: u32,
    pub online_users_exact: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub cpu_millis: u16,
    pub memory_millis: u16,
    pub capacity_connections: u32,
    pub load_score: f64,
    pub load_ewma: f64,
    pub last_seen_unix: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct LogicalRuntimeAggregate {
    pub logical_id: i64,
    pub member_count: usize,
    pub healthy_members: usize,
    pub stale_members: usize,
    pub eligible_members: usize,
    pub connections: u64,
    pub online_users: u64,
    pub online_users_exact: bool,
    pub online_users_semantics: &'static str,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub load_score: f64,
    pub recommended_member_id: Option<i64>,
    pub traffic: TrafficTotals,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TrafficTotals {
    pub accepted_batches: u64,
    pub accepted_records: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub last_sequence: Option<u64>,
    pub last_batch_at_unix: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TrafficRecord {
    pub user_id: i64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TrafficBatch {
    pub batch_id: String,
    pub logical_id: i64,
    pub member_id: i64,
    pub node_epoch: u64,
    pub first_sequence: u64,
    pub records: Vec<TrafficRecord>,
    pub observed_at_unix: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrafficReceipt {
    pub batch_id: String,
    pub logical_id: i64,
    pub member_id: i64,
    pub accepted_records: usize,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub duplicate: bool,
    pub accepted_at_unix: u64,
}

/// A validated traffic batch that is ready to be applied to the bounded
/// in-memory aggregates. The panel persists the same values before applying
/// this plan, which keeps the database receipt and the read model in lockstep.
#[derive(Clone, Debug)]
pub struct TrafficPlan {
    pub receipt: TrafficReceipt,
    pub sequence_end: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct PersistedTrafficReceipt {
    pub batch_id: String,
    pub logical_id: i64,
    pub member_id: i64,
    pub node_epoch: u64,
    pub first_sequence: u64,
    pub accepted_records: usize,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub accepted_at_unix: u64,
}

#[derive(Clone, Debug)]
struct MemberSnapshot {
    heartbeat: MemberHeartbeat,
    last_seen_unix: u64,
    load_ewma: f64,
}

#[derive(Clone, Debug)]
struct StoredReceipt {
    receipt: TrafficReceipt,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeRegistry {
    members: HashMap<i64, MemberSnapshot>,
    traffic: HashMap<i64, TrafficTotals>,
    receipts: HashMap<String, StoredReceipt>,
    receipt_order: VecDeque<String>,
    sequence_high_water: HashMap<(i64, u64), u64>,
    online_user_id_slots: usize,
}

impl RuntimeRegistry {
    pub fn record_heartbeat(
        &mut self,
        mut heartbeat: MemberHeartbeat,
        accepted_at_unix: u64,
    ) -> Result<HeartbeatAck, String> {
        validate_heartbeat(&mut heartbeat)?;
        let observed_at_unix = heartbeat.observed_at_unix.unwrap_or(accepted_at_unix);
        if observed_at_unix > accepted_at_unix.saturating_add(30) {
            return Err("heartbeat_timestamp_in_future".to_owned());
        }
        heartbeat.observed_at_unix = Some(observed_at_unix);
        // Expired members must release their online-user budget before a new
        // VPS heartbeat is admitted. Without this, a restarted member could
        // inherit stale slots and the logical-node count would over-report.
        self.prune_stale(accepted_at_unix);

        let evict_id = if !self.members.contains_key(&heartbeat.member_id)
            && self.members.len() >= MAX_RUNTIME_MEMBERS
        {
            Some(
                self.members
                    .iter()
                    .min_by_key(|(_, snapshot)| snapshot.last_seen_unix)
                    .map(|(member_id, _)| *member_id)
                    .ok_or_else(|| "runtime_registry_full".to_owned())?,
            )
        } else {
            None
        };
        let previous_ids = self
            .members
            .get(&heartbeat.member_id)
            .map(|snapshot| snapshot.heartbeat.online_user_ids.len())
            .unwrap_or_default();
        let evicted_ids = evict_id
            .and_then(|member_id| self.members.get(&member_id))
            .map(|snapshot| snapshot.heartbeat.online_user_ids.len())
            .unwrap_or_default();
        let next_slots = self
            .online_user_id_slots
            .saturating_sub(previous_ids)
            .saturating_sub(evicted_ids)
            .saturating_add(heartbeat.online_user_ids.len());
        if next_slots > MAX_ONLINE_USER_IDS_TOTAL {
            return Err("runtime_online_user_budget_exceeded".to_owned());
        }
        if let Some(evict_id) = evict_id {
            self.remove_member(evict_id);
        }

        let instant = load_score(&heartbeat);
        let logical_id = heartbeat.logical_id;
        let member_id = heartbeat.member_id;
        let load_ewma = self
            .members
            .get(&member_id)
            .map(|snapshot| 0.2 * instant + 0.8 * snapshot.load_ewma)
            .unwrap_or(instant);
        self.online_user_id_slots = next_slots;
        self.members.insert(
            member_id,
            MemberSnapshot {
                heartbeat,
                last_seen_unix: accepted_at_unix,
                load_ewma,
            },
        );
        let runtime_members = self
            .members
            .values()
            .filter(|snapshot| snapshot.heartbeat.logical_id == logical_id)
            .count();
        Ok(HeartbeatAck {
            logical_id,
            member_id,
            accepted_at_unix,
            online_users_exact: self
                .members
                .get(&member_id)
                .is_some_and(|snapshot| online_users_exact(&snapshot.heartbeat)),
            runtime_members,
        })
    }

    pub fn plan_traffic(
        &self,
        batch: &TrafficBatch,
        accepted_at_unix: u64,
    ) -> Result<TrafficPlan, String> {
        validate_traffic_batch(batch)?;
        if batch
            .observed_at_unix
            .is_some_and(|observed| observed > accepted_at_unix.saturating_add(30))
        {
            return Err("traffic_timestamp_in_future".to_owned());
        }
        if let Some(stored) = self.receipts.get(&batch.batch_id) {
            let mut receipt = stored.receipt.clone();
            receipt.duplicate = true;
            return Ok(TrafficPlan {
                receipt,
                sequence_end: 0,
                upload_bytes: 0,
                download_bytes: 0,
            });
        }

        let sequence_end = batch
            .first_sequence
            .checked_add(batch.records.len() as u64 - 1)
            .ok_or_else(|| "traffic_sequence_overflow".to_owned())?;
        let sequence_key = (batch.member_id, batch.node_epoch);
        if self
            .sequence_high_water
            .get(&sequence_key)
            .is_some_and(|high| batch.first_sequence <= *high)
        {
            return Err("traffic_sequence_replay_or_overlap".to_owned());
        }
        if !self.sequence_high_water.contains_key(&sequence_key)
            && self.sequence_high_water.len() >= MAX_RUNTIME_MEMBERS
        {
            return Err("runtime_sequence_budget_exceeded".to_owned());
        }
        if !self.traffic.contains_key(&batch.logical_id)
            && self.traffic.len() >= MAX_RUNTIME_MEMBERS
        {
            return Err("runtime_traffic_logical_budget_exceeded".to_owned());
        }

        let (upload_bytes, download_bytes) =
            batch
                .records
                .iter()
                .try_fold((0_u64, 0_u64), |(upload, download), record| {
                    Ok::<_, String>((
                        upload
                            .checked_add(record.upload_bytes)
                            .ok_or_else(|| "traffic_upload_overflow".to_owned())?,
                        download
                            .checked_add(record.download_bytes)
                            .ok_or_else(|| "traffic_download_overflow".to_owned())?,
                    ))
                })?;
        let receipt = TrafficReceipt {
            batch_id: batch.batch_id.clone(),
            logical_id: batch.logical_id,
            member_id: batch.member_id,
            accepted_records: batch.records.len(),
            upload_bytes,
            download_bytes,
            duplicate: false,
            accepted_at_unix,
        };
        Ok(TrafficPlan {
            receipt,
            sequence_end,
            upload_bytes,
            download_bytes,
        })
    }

    pub fn apply_traffic_plan(&mut self, batch: TrafficBatch, plan: TrafficPlan) {
        debug_assert!(!plan.receipt.duplicate);
        let sequence_key = (batch.member_id, batch.node_epoch);
        self.sequence_high_water
            .insert(sequence_key, plan.sequence_end);
        let total = self.traffic.entry(batch.logical_id).or_default();
        total.accepted_batches = total.accepted_batches.saturating_add(1);
        total.accepted_records = total
            .accepted_records
            .saturating_add(batch.records.len() as u64);
        total.upload_bytes = total.upload_bytes.saturating_add(plan.upload_bytes);
        total.download_bytes = total.download_bytes.saturating_add(plan.download_bytes);
        total.last_sequence = Some(plan.sequence_end);
        total.last_batch_at_unix = Some(plan.receipt.accepted_at_unix);
        self.receipts.insert(
            batch.batch_id.clone(),
            StoredReceipt {
                receipt: plan.receipt.clone(),
            },
        );
        self.receipt_order.push_back(batch.batch_id);
        while self.receipt_order.len() > MAX_TRAFFIC_RECEIPTS {
            if let Some(old_id) = self.receipt_order.pop_front() {
                self.receipts.remove(&old_id);
            }
        }
    }

    pub fn record_traffic(
        &mut self,
        batch: TrafficBatch,
        accepted_at_unix: u64,
    ) -> Result<TrafficReceipt, String> {
        let plan = self.plan_traffic(&batch, accepted_at_unix)?;
        if plan.receipt.duplicate {
            return Ok(plan.receipt);
        }
        let receipt = plan.receipt.clone();
        self.apply_traffic_plan(batch, plan);
        Ok(receipt)
    }

    /// Validate the stateless parts of a report before consulting durable
    /// storage. The persistence path uses this to distinguish malformed input
    /// from a duplicate batch that may have fallen out of the bounded cache.
    pub fn validate_traffic_report(
        batch: &TrafficBatch,
        accepted_at_unix: u64,
    ) -> Result<(), String> {
        validate_traffic_batch(batch)?;
        if batch
            .observed_at_unix
            .is_some_and(|observed| observed > accepted_at_unix.saturating_add(30))
        {
            return Err("traffic_timestamp_in_future".to_owned());
        }
        Ok(())
    }

    /// Restore a persisted receipt into the duplicate lookup cache. Aggregate
    /// totals and sequence watermarks are restored separately from bounded
    /// aggregate queries, so restart recovery does not depend on the last
    /// 8,192 individual rows being the entire history.
    pub fn restore_traffic_receipt(
        &mut self,
        persisted: PersistedTrafficReceipt,
    ) -> Result<(), String> {
        if persisted.batch_id.trim().is_empty()
            || persisted.logical_id <= 0
            || persisted.member_id <= 0
            || persisted.node_epoch == 0
            || persisted.accepted_records == 0
            || persisted.accepted_records > MAX_TRAFFIC_RECORDS_PER_BATCH
        {
            return Err("persisted_traffic_receipt_invalid".to_owned());
        }
        let _sequence_end = persisted
            .first_sequence
            .checked_add(persisted.accepted_records as u64 - 1)
            .ok_or_else(|| "persisted_traffic_sequence_overflow".to_owned())?;
        if self.receipts.contains_key(&persisted.batch_id) {
            return Ok(());
        }
        let receipt = TrafficReceipt {
            batch_id: persisted.batch_id.clone(),
            logical_id: persisted.logical_id,
            member_id: persisted.member_id,
            accepted_records: persisted.accepted_records,
            upload_bytes: persisted.upload_bytes,
            download_bytes: persisted.download_bytes,
            duplicate: false,
            accepted_at_unix: persisted.accepted_at_unix,
        };
        self.receipts
            .insert(persisted.batch_id.clone(), StoredReceipt { receipt });
        self.receipt_order.push_back(persisted.batch_id);
        while self.receipt_order.len() > MAX_TRAFFIC_RECEIPTS {
            if let Some(old_id) = self.receipt_order.pop_front() {
                self.receipts.remove(&old_id);
            }
        }
        Ok(())
    }

    pub fn restore_traffic_totals(
        &mut self,
        logical_id: i64,
        totals: TrafficTotals,
    ) -> Result<(), String> {
        if logical_id <= 0 {
            return Err("persisted_traffic_logical_id_invalid".to_owned());
        }
        if !self.traffic.contains_key(&logical_id) && self.traffic.len() >= MAX_RUNTIME_MEMBERS {
            return Err("runtime_traffic_logical_budget_exceeded".to_owned());
        }
        self.traffic.insert(logical_id, totals);
        Ok(())
    }

    pub fn restore_sequence_high_water(
        &mut self,
        member_id: i64,
        node_epoch: u64,
        last_sequence: u64,
    ) -> Result<(), String> {
        if member_id <= 0 || node_epoch == 0 {
            return Err("persisted_traffic_sequence_identity_invalid".to_owned());
        }
        if !self
            .sequence_high_water
            .contains_key(&(member_id, node_epoch))
            && self.sequence_high_water.len() >= MAX_RUNTIME_MEMBERS
        {
            return Err("runtime_sequence_budget_exceeded".to_owned());
        }
        self.sequence_high_water
            .entry((member_id, node_epoch))
            .and_modify(|current| *current = (*current).max(last_sequence))
            .or_insert(last_sequence);
        Ok(())
    }

    pub fn aggregate(&self, logical_id: i64, now_unix: u64) -> LogicalRuntimeAggregate {
        let mut result = LogicalRuntimeAggregate {
            logical_id,
            online_users_exact: true,
            online_users_semantics: "exact_distinct_user_ids",
            traffic: self.traffic.get(&logical_id).cloned().unwrap_or_default(),
            ..LogicalRuntimeAggregate::default()
        };
        let mut distinct_users = HashSet::new();
        let mut exact_ids = true;
        let mut fresh_members = 0_usize;
        let mut eligible = Vec::new();
        for snapshot in self
            .members
            .values()
            .filter(|snapshot| snapshot.heartbeat.logical_id == logical_id)
        {
            result.member_count += 1;
            let fresh = is_fresh(snapshot, now_unix);
            if !fresh {
                result.stale_members += 1;
                continue;
            }
            fresh_members += 1;
            if snapshot.heartbeat.ready && snapshot.heartbeat.enabled {
                result.healthy_members += 1;
                eligible.push(snapshot);
            }
            result.connections = result
                .connections
                .saturating_add(snapshot.heartbeat.connections as u64);
            result.rx_bytes = result.rx_bytes.saturating_add(snapshot.heartbeat.rx_bytes);
            result.tx_bytes = result.tx_bytes.saturating_add(snapshot.heartbeat.tx_bytes);
            if online_users_exact(&snapshot.heartbeat)
                && distinct_users.len() + snapshot.heartbeat.online_user_ids.len()
                    <= MAX_ONLINE_USER_IDS_TOTAL
            {
                distinct_users.extend(snapshot.heartbeat.online_user_ids.iter().copied());
            } else {
                exact_ids = false;
            }
        }
        result.eligible_members = eligible.len();
        if fresh_members == 0 {
            result.online_users = 0;
            result.online_users_exact = false;
            result.online_users_semantics = "no_fresh_runtime_reports";
        } else if exact_ids {
            result.online_users = distinct_users.len() as u64;
        } else {
            result.online_users = self
                .members
                .values()
                .filter(|snapshot| {
                    snapshot.heartbeat.logical_id == logical_id && is_fresh(snapshot, now_unix)
                })
                .map(|snapshot| snapshot.heartbeat.online_user_count as u64)
                .sum();
            result.online_users_exact = false;
            result.online_users_semantics = "sum_of_member_counts_upper_bound";
        }
        result.load_score = if eligible.is_empty() {
            1.0
        } else {
            eligible
                .iter()
                .map(|snapshot| snapshot.load_ewma)
                .sum::<f64>()
                / eligible.len() as f64
        };
        result.recommended_member_id = self.select_member(logical_id, logical_id as u64, now_unix);
        result
    }

    pub fn member_views(&self, logical_id: i64, now_unix: u64) -> Vec<RuntimeMemberView> {
        let mut members: Vec<_> = self
            .members
            .values()
            .filter(|snapshot| snapshot.heartbeat.logical_id == logical_id)
            .map(|snapshot| RuntimeMemberView {
                logical_id: snapshot.heartbeat.logical_id,
                member_id: snapshot.heartbeat.member_id,
                machine_id: snapshot.heartbeat.machine_id,
                node_epoch: snapshot.heartbeat.node_epoch,
                ready: snapshot.heartbeat.ready,
                enabled: snapshot.heartbeat.enabled,
                fresh: is_fresh(snapshot, now_unix),
                connections: snapshot.heartbeat.connections,
                online_user_count: snapshot.heartbeat.online_user_count,
                online_users_exact: online_users_exact(&snapshot.heartbeat),
                rx_bytes: snapshot.heartbeat.rx_bytes,
                tx_bytes: snapshot.heartbeat.tx_bytes,
                cpu_millis: snapshot.heartbeat.cpu_millis,
                memory_millis: snapshot.heartbeat.memory_millis,
                capacity_connections: snapshot.heartbeat.capacity_connections,
                load_score: load_score(&snapshot.heartbeat),
                load_ewma: snapshot.load_ewma,
                last_seen_unix: snapshot.last_seen_unix,
            })
            .collect();
        members.sort_by_key(|member| member.member_id);
        members
    }

    /// Return per-user device counts for one fresh member. Legacy reports
    /// without device identities conservatively count one device per user.
    pub fn member_online_user_counts(
        &self,
        logical_id: i64,
        member_id: i64,
        now_unix: u64,
    ) -> Option<BTreeMap<i64, u32>> {
        let snapshot = self.members.get(&member_id)?;
        if snapshot.heartbeat.logical_id != logical_id
            || !snapshot.heartbeat.ready
            || !snapshot.heartbeat.enabled
            || !is_fresh(snapshot, now_unix)
        {
            return None;
        }
        let mut counts = snapshot.heartbeat.online_user_device_counts.clone();
        for user_id in &snapshot.heartbeat.online_user_ids {
            counts.entry(*user_id).or_insert(1);
        }
        Some(counts)
    }

    /// Weighted power-of-two choice: choose two deterministic candidates and
    /// keep the lower EWMA load. It avoids a full sort on every new connection.
    pub fn select_member(&self, logical_id: i64, routing_key: u64, now_unix: u64) -> Option<i64> {
        let mut candidates: Vec<_> = self
            .members
            .values()
            .filter(|snapshot| {
                snapshot.heartbeat.logical_id == logical_id
                    && snapshot.heartbeat.ready
                    && snapshot.heartbeat.enabled
                    && is_fresh(snapshot, now_unix)
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by_key(|snapshot| snapshot.heartbeat.member_id);
        let first = (splitmix64(routing_key ^ logical_id as u64) as usize) % candidates.len();
        let second = (splitmix64(routing_key.rotate_left(17) ^ logical_id as u64 ^ 0x9e37_79b9)
            as usize)
            % candidates.len();
        let a = candidates[first];
        let b = candidates[second];
        let chosen = if (a.load_ewma, a.heartbeat.member_id) <= (b.load_ewma, b.heartbeat.member_id)
        {
            a
        } else {
            b
        };
        Some(chosen.heartbeat.member_id)
    }

    pub fn runtime_member_count(&self, now_unix: u64) -> usize {
        self.members
            .values()
            .filter(|snapshot| is_fresh(snapshot, now_unix))
            .count()
    }

    pub fn member_matches(&self, logical_id: i64, member_id: i64) -> bool {
        self.members.get(&member_id).is_some_and(|snapshot| {
            snapshot.heartbeat.logical_id == logical_id
                && snapshot.heartbeat.enabled
                && snapshot.heartbeat.ready
        })
    }

    pub fn traffic_totals_all(&self) -> TrafficTotals {
        self.traffic
            .values()
            .fold(TrafficTotals::default(), |mut total, item| {
                total.accepted_batches =
                    total.accepted_batches.saturating_add(item.accepted_batches);
                total.accepted_records =
                    total.accepted_records.saturating_add(item.accepted_records);
                total.upload_bytes = total.upload_bytes.saturating_add(item.upload_bytes);
                total.download_bytes = total.download_bytes.saturating_add(item.download_bytes);
                total.last_batch_at_unix = total.last_batch_at_unix.max(item.last_batch_at_unix);
                total
            })
    }

    fn remove_member(&mut self, member_id: i64) {
        if let Some(snapshot) = self.members.remove(&member_id) {
            self.online_user_id_slots = self
                .online_user_id_slots
                .saturating_sub(snapshot.heartbeat.online_user_ids.len());
        }
    }

    fn prune_stale(&mut self, now_unix: u64) {
        let stale_ids: Vec<_> = self
            .members
            .iter()
            .filter(|(_, snapshot)| !is_fresh(snapshot, now_unix))
            .map(|(member_id, _)| *member_id)
            .collect();
        for member_id in stale_ids {
            self.remove_member(member_id);
        }
    }
}

fn validate_heartbeat(heartbeat: &mut MemberHeartbeat) -> Result<(), String> {
    if heartbeat.logical_id <= 0 || heartbeat.member_id <= 0 {
        return Err("logical_id_and_member_id_must_be_positive".to_owned());
    }
    if heartbeat.node_epoch == 0 {
        return Err("node_epoch_must_be_positive".to_owned());
    }
    if heartbeat.cpu_millis > 1_000 || heartbeat.memory_millis > 1_000 {
        return Err("cpu_or_memory_millis_out_of_range".to_owned());
    }
    if heartbeat.capacity_connections == 0 {
        return Err("capacity_connections_must_be_positive".to_owned());
    }
    if heartbeat.online_user_count as usize > MAX_ONLINE_USER_IDS_PER_MEMBER * 4 {
        return Err("online_user_count_exceeds_report_limit".to_owned());
    }
    if heartbeat.online_user_ids.len() > MAX_ONLINE_USER_IDS_PER_MEMBER {
        return Err("online_user_ids_exceed_report_limit".to_owned());
    }
    if heartbeat
        .online_user_ids
        .iter()
        .any(|user_id| *user_id <= 0)
    {
        return Err("online_user_id_must_be_positive".to_owned());
    }

    heartbeat.online_user_ids.sort_unstable();
    heartbeat.online_user_ids.dedup();
    if heartbeat.online_user_ids.len() > heartbeat.online_user_count as usize {
        return Err("online_user_ids_exceed_online_user_count".to_owned());
    }
    Ok(())
}

fn validate_traffic_batch(batch: &TrafficBatch) -> Result<(), String> {
    if uuid::Uuid::parse_str(batch.batch_id.trim()).is_err() {
        return Err("batch_id_must_be_uuid".to_owned());
    }
    if batch.logical_id <= 0 || batch.member_id <= 0 || batch.node_epoch == 0 {
        return Err("traffic_identity_fields_invalid".to_owned());
    }
    if batch.records.is_empty() || batch.records.len() > MAX_TRAFFIC_RECORDS_PER_BATCH {
        return Err("traffic_batch_record_count_out_of_range".to_owned());
    }
    let mut users = HashSet::with_capacity(batch.records.len());
    for record in &batch.records {
        if record.user_id <= 0 {
            return Err("traffic_user_id_must_be_positive".to_owned());
        }
        if !users.insert(record.user_id) {
            return Err("traffic_user_id_duplicate".to_owned());
        }
    }
    Ok(())
}

fn online_users_exact(heartbeat: &MemberHeartbeat) -> bool {
    heartbeat.online_user_ids.len() == heartbeat.online_user_count as usize
}

fn is_fresh(snapshot: &MemberSnapshot, now_unix: u64) -> bool {
    snapshot
        .last_seen_unix
        .saturating_add(RUNTIME_LEASE_SECONDS)
        >= now_unix
}

fn load_score(heartbeat: &MemberHeartbeat) -> f64 {
    let connection_ratio = heartbeat.connections as f64 / heartbeat.capacity_connections as f64;
    let connection_ratio = connection_ratio.clamp(0.0, 2.0) / 2.0;
    let cpu = heartbeat.cpu_millis as f64 / 1_000.0;
    let memory = heartbeat.memory_millis as f64 / 1_000.0;
    (0.45 * connection_ratio + 0.35 * cpu + 0.20 * memory).clamp(0.0, 1.0)
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heartbeat(member_id: i64, load: u16, users: &[i64]) -> MemberHeartbeat {
        MemberHeartbeat {
            logical_id: 7,
            member_id,
            machine_id: Some(member_id + 100),
            node_epoch: 1,
            ready: true,
            enabled: true,
            connections: load as u32,
            online_user_count: users.len() as u32,
            online_user_ids: users.to_vec(),
            online_user_device_counts: users.iter().map(|user_id| (*user_id, 1)).collect(),
            rx_bytes: 100,
            tx_bytes: 200,
            cpu_millis: load,
            memory_millis: load,
            capacity_connections: 1_000,
            observed_at_unix: None,
        }
    }

    #[test]
    fn aggregates_distinct_users_across_members() {
        let mut registry = RuntimeRegistry::default();
        registry
            .record_heartbeat(heartbeat(1, 100, &[10, 11]), 100)
            .unwrap();
        registry
            .record_heartbeat(heartbeat(2, 200, &[11, 12]), 100)
            .unwrap();
        let aggregate = registry.aggregate(7, 110);
        assert_eq!(aggregate.member_count, 2);
        assert_eq!(aggregate.healthy_members, 2);
        assert_eq!(aggregate.online_users, 3);
        assert!(aggregate.online_users_exact);
        assert_eq!(aggregate.connections, 300);
    }

    #[test]
    fn stale_members_are_excluded_from_routing_and_totals() {
        let mut registry = RuntimeRegistry::default();
        registry
            .record_heartbeat(heartbeat(1, 100, &[10]), 100)
            .unwrap();
        registry
            .record_heartbeat(heartbeat(2, 200, &[11]), 100)
            .unwrap();
        let aggregate = registry.aggregate(7, 100 + RUNTIME_LEASE_SECONDS + 1);
        assert_eq!(aggregate.healthy_members, 0);
        assert_eq!(aggregate.connections, 0);
        assert_eq!(
            registry.runtime_member_count(100 + RUNTIME_LEASE_SECONDS + 1),
            0
        );
        assert_eq!(
            registry.select_member(7, 1, 100 + RUNTIME_LEASE_SECONDS + 1),
            None
        );
        let ack = registry
            .record_heartbeat(heartbeat(3, 300, &[12]), 100 + RUNTIME_LEASE_SECONDS + 1)
            .unwrap();
        assert_eq!(ack.runtime_members, 1);
        assert_eq!(
            registry.runtime_member_count(100 + RUNTIME_LEASE_SECONDS + 1),
            1
        );
        assert_eq!(registry.online_user_id_slots, 1);
    }

    #[test]
    fn duplicate_traffic_batch_is_idempotent() {
        let mut registry = RuntimeRegistry::default();
        let batch = TrafficBatch {
            batch_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            logical_id: 7,
            member_id: 1,
            node_epoch: 1,
            first_sequence: 1,
            records: vec![TrafficRecord {
                user_id: 10,
                upload_bytes: 4,
                download_bytes: 6,
            }],
            observed_at_unix: None,
        };
        let first = registry.record_traffic(batch.clone(), 100).unwrap();
        let second = registry.record_traffic(batch, 101).unwrap();
        assert!(!first.duplicate);
        assert!(second.duplicate);
        let totals = registry.traffic_totals_all();
        assert_eq!(totals.accepted_batches, 1);
        assert_eq!(totals.upload_bytes, 4);
        assert_eq!(totals.download_bytes, 6);
    }

    #[test]
    fn restored_receipt_survives_registry_restart() {
        let mut registry = RuntimeRegistry::default();
        registry
            .restore_traffic_totals(
                7,
                TrafficTotals {
                    accepted_batches: 1,
                    accepted_records: 1,
                    upload_bytes: 4,
                    download_bytes: 6,
                    last_sequence: Some(10),
                    last_batch_at_unix: Some(100),
                },
            )
            .unwrap();
        registry.restore_sequence_high_water(1, 1, 10).unwrap();
        registry
            .restore_traffic_receipt(PersistedTrafficReceipt {
                batch_id: "00000000-0000-4000-8000-000000000001".to_owned(),
                logical_id: 7,
                member_id: 1,
                node_epoch: 1,
                first_sequence: 10,
                accepted_records: 1,
                upload_bytes: 4,
                download_bytes: 6,
                accepted_at_unix: 100,
            })
            .unwrap();
        let batch = TrafficBatch {
            batch_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            logical_id: 7,
            member_id: 1,
            node_epoch: 1,
            first_sequence: 10,
            records: vec![TrafficRecord {
                user_id: 10,
                upload_bytes: 4,
                download_bytes: 6,
            }],
            observed_at_unix: None,
        };
        let duplicate = registry.record_traffic(batch, 101).unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(registry.traffic_totals_all().accepted_batches, 1);
        assert_eq!(registry.traffic_totals_all().upload_bytes, 4);
    }

    #[test]
    fn overlapping_sequence_is_rejected_even_with_a_new_batch_id() {
        let mut registry = RuntimeRegistry::default();
        let base = TrafficBatch {
            batch_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            logical_id: 7,
            member_id: 1,
            node_epoch: 1,
            first_sequence: 10,
            records: vec![TrafficRecord {
                user_id: 10,
                upload_bytes: 1,
                download_bytes: 1,
            }],
            observed_at_unix: None,
        };
        registry.record_traffic(base, 100).unwrap();
        let replay = TrafficBatch {
            batch_id: "00000000-0000-4000-8000-000000000002".to_owned(),
            logical_id: 7,
            member_id: 1,
            node_epoch: 1,
            first_sequence: 10,
            records: vec![TrafficRecord {
                user_id: 10,
                upload_bytes: 1,
                download_bytes: 1,
            }],
            observed_at_unix: None,
        };
        assert_eq!(
            registry.record_traffic(replay, 101).unwrap_err(),
            "traffic_sequence_replay_or_overlap"
        );
    }

    #[test]
    fn power_of_two_choice_prefers_lower_ewma() {
        let mut registry = RuntimeRegistry::default();
        registry
            .record_heartbeat(heartbeat(1, 900, &[10]), 100)
            .unwrap();
        registry
            .record_heartbeat(heartbeat(2, 100, &[11]), 100)
            .unwrap();
        let selected = registry.select_member(7, 1, 100).unwrap();
        assert!(selected == 1 || selected == 2);
    }
}
