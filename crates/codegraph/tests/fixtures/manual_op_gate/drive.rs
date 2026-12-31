//! The hand-written operation legs of `statement_count_runtime_tests` (issue
//! #1115), driven over HTTP on every leg (both providers, statement functions
//! on and off):
//!
//! - in the request: N sibling records, the run's contained lists and its
//!   state in one transaction, measured for 2 and 10 records; an `Err` after
//!   a write, a failing bulk item and an illegal transition leave nothing;
//! - in the background: 202 with the record moved, then the outcome on the
//!   record. Two organizations at once stay apart; a job whose lease runs
//!   out under a live run is not run twice; a refusal, a crash on every attempt, an interrupted
//!   run and a revoked key each end on the record with a reason; a logged-in
//!   member's job runs, and stops running once their role changes. A waiting
//!   job is cancelled at once and a running one before it commits; every
//!   finished job tells the webhook that subscribed to it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{StatementCounter, WireReport, data_id, http, settle, with_status};
use codegraph_ops::pg::PgTarget;

/// What the legs need besides the API.
pub struct ManualCtx<'a> {
    pub counter: &'a StatementCounter,
    pub base: &'a str,
    pub db: &'a PgTarget,
    pub api_key: &'a str,
    pub other_org_key: &'a str,
    /// A JWT of a `member` of the key's organization, and that user's id.
    pub member_jwt: &'a str,
    pub member: &'a str,
}

async fn sql(db: &PgTarget, statement: &str) -> Result<String, String> {
    codegraph_ops::db::psql_query(db, statement)
        .await
        .map(|out| out.trim().to_string())
        .map_err(|e| format!("{statement}: {e}"))
}

fn json(body: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(body).map_err(|e| format!("non-JSON body ({e}): {body}"))
}

fn expect(what: &str, found: &serde_json::Value, wanted: &serde_json::Value) -> Result<(), String> {
    if found == wanted {
        Ok(())
    } else {
        Err(format!("{what}: expected {wanted}, got {found}"))
    }
}

impl ManualCtx<'_> {
    async fn new_run(&self, key: &str) -> Result<String, String> {
        let url = format!("{}/run", self.base);
        let body = r#"{"title":"march","run_status":"Draft","total":0}"#;
        let (status, body) = http("POST", &url, key, Some(body)).await;
        if status != 201 {
            return Err(format!("create run answered {status}: {body}"));
        }
        Ok(data_id(&body))
    }

    async fn act(&self, key: &str, run: &str, op: &str, body: &str) -> (u16, String) {
        let url = format!("{}/run/{run}/actions/{op}", self.base);
        http("POST", &url, key, Some(body)).await
    }

    async fn run(&self, key: &str, run: &str) -> Result<serde_json::Value, String> {
        let (status, body) = http("GET", &format!("{}/run/{run}", self.base), key, None).await;
        if status != 200 {
            return Err(format!("get run answered {status}: {body}"));
        }
        Ok(json(&body)?["data"].clone())
    }

    /// The run's taxes as the owner sees them, past row-level security.
    async fn taxes(&self, run: &str) -> Result<String, String> {
        sql(
            self.db,
            &format!("SELECT count(*) FROM time.tax WHERE run_id = '{run}';"),
        )
        .await
    }

    /// Start `calculate`; the job's id.
    async fn start(&self, key: &str, run: &str, body: &str) -> Result<String, String> {
        let (status, answer) = self.act(key, run, "calculate", body).await;
        let value = json(&answer)?;
        if status != 202 {
            return Err(format!("calculate answered {status}: {answer}"));
        }
        // The transition and the job committed together.
        expect(
            "the 202 carries the moved record",
            &value["data"]["run_status"],
            &"Calculating".into(),
        )?;
        value["meta"]["job_id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("no job id: {answer}"))
    }

    /// The operation as the API reports it.
    async fn operation(&self, key: &str, job: &str) -> Result<serde_json::Value, String> {
        let url = format!("{}/operations/{job}", self.base);
        let (status, body) = http("GET", &url, key, None).await;
        if status != 200 {
            return Err(format!("get operation answered {status}: {body}"));
        }
        Ok(json(&body)?["data"].clone())
    }

    async fn job(&self, job: &str, column: &str) -> Result<String, String> {
        sql(
            self.db,
            &format!("SELECT {column} FROM platform.operation_job WHERE id = '{job}';"),
        )
        .await
    }

    /// Wait until `column` of the job reads `wanted`.
    async fn wait_job(&self, job: &str, column: &str, wanted: &str) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let found = self.job(job, column).await?;
            if found == wanted {
                return Ok(());
            }
            if Instant::now() > deadline {
                let row = self.job(job, "to_jsonb(operation_job)").await?;
                return Err(format!("job {column} never read `{wanted}`: {row}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Make a put-back job due now (the backoff is minutes).
    async fn make_due(&self, job: &str) -> Result<(), String> {
        sql(
            self.db,
            &format!(
                "UPDATE platform.operation_job SET next_attempt_at = now() WHERE id = '{job}';"
            ),
        )
        .await
        .map(|_| ())
    }

    async fn expect_failed(&self, run: &str, job: &str, reason: &str) -> Result<(), String> {
        self.expect_closed(run, job, "failed", reason).await
    }

    /// The job ended as `status`, its record took the failure transition with
    /// the reason, and the body left nothing.
    async fn expect_closed(
        &self,
        run: &str,
        job: &str,
        status: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.wait_job(job, "status", status).await?;
        let record = self.run(self.api_key, run).await?;
        expect(
            "the failed run's state",
            &record["run_status"],
            &"Failed".into(),
        )?;
        let operation = self.operation(self.api_key, job).await?;
        expect(
            "the operation's status",
            &operation["status"],
            &status.into(),
        )?;
        expect(
            "the operation's reason is the record's",
            &operation["error"],
            &record["failure_reason"],
        )?;
        let found = record["failure_reason"].as_str().unwrap_or_default();
        if !found.contains(reason) {
            return Err(format!("the reason must say `{reason}`, got `{found}`"));
        }
        // The body's writes rolled back with it.
        expect(
            "a failed run keeps no tax",
            &self.taxes(run).await?.into(),
            &"0".into(),
        )
    }

    /// Ask to cancel `job`; its status is the answer's.
    async fn cancel(&self, key: &str, job: &str, wanted: u16) -> Result<serde_json::Value, String> {
        let url = format!("{}/operations/{job}/cancel", self.base);
        let (status, body) = http("POST", &url, key, None).await;
        if status != wanted {
            return Err(format!("cancel answered {status}, not {wanted}: {body}"));
        }
        json(&body)
    }

    async fn cancelling(&self) -> Result<(), String> {
        // Waiting for its next try: cancelled at once, and never tried again.
        let run = self.new_run(self.api_key).await?;
        let job = self
            .start(self.api_key, &run, r#"{"mode":"crash"}"#)
            .await?;
        self.wait_job(&job, "attempts || status", "1pending")
            .await?;
        let answer = self.cancel(self.api_key, &job, 200).await?;
        expect(
            "a waiting job's cancel",
            &answer["data"]["status"],
            &"cancelled".into(),
        )?;
        self.expect_closed(&run, &job, "cancelled", "was cancelled")
            .await?;
        self.make_due(&job).await?;
        self.cancel(self.api_key, &job, 200).await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        expect(
            "a cancelled job stays cancelled",
            &self.job(&job, "attempts || status").await?.into(),
            &"1cancelled".into(),
        )?;

        // Running: only its own session or an administrator may stop it, and
        // what it wrote is rolled back.
        let run = self.new_run(self.api_key).await?;
        let job = self.start(self.api_key, &run, r#"{"mode":"slow"}"#).await?;
        self.wait_job(&job, "status", "running").await?;
        self.cancel(self.other_org_key, &job, 404).await?;
        self.cancel(self.member_jwt, &job, 403).await?;
        let answer = self.cancel(self.api_key, &job, 202).await?;
        expect(
            "a running job's cancel",
            &answer["data"]["status"],
            &"running".into(),
        )?;
        if answer["data"]["cancel_requested_at"].is_null() {
            return Err(format!("the request is not recorded: {answer}"));
        }
        self.expect_closed(&run, &job, "cancelled", "was cancelled")
            .await?;

        // Too late.
        let run = self.new_run(self.api_key).await?;
        let job = self.start(self.api_key, &run, "{}").await?;
        self.wait_job(&job, "status", "succeeded").await?;
        self.cancel(self.api_key, &job, 409).await.map(|_| ())
    }

    /// Subscribe a webhook that nobody answers to the finished operations.
    async fn subscribe(&self) -> Result<(), String> {
        sql(
            self.db,
            "INSERT INTO platform.webhook_endpoint (id, tenant_id, url, hmac_secret) VALUES \
             ('00000000-0000-4000-8000-0000000000e1', '00000000-0000-0000-0000-000000000001', \
              'http://127.0.0.1:9/', 'secret'); \
             INSERT INTO platform.event_subscription \
             (id, tenant_id, subscriber_type, subscriber_id, event_domain, event_entity) VALUES \
             ('00000000-0000-4000-8000-0000000000e2', '00000000-0000-0000-0000-000000000001', \
              'webhook', '00000000-0000-4000-8000-0000000000e1', 'time', 'background_operation');",
        )
        .await
        .map(|_| ())
    }

    /// One event per finished job of the subscribed organization, whether the
    /// app has taken it off the queue (the monolith) or not (a worker without
    /// webhooks), and none of the other organization's.
    async fn expect_events(&self) -> Result<(), String> {
        let wanted = "SELECT string_agg(j.id || ' operation_' || j.status, ',' ORDER BY j.id) \
             FROM platform.operation_job j \
             WHERE j.organization_id = '00000000-0000-0000-0000-000000000001' \
               AND j.finished_at IS NOT NULL;";
        let found = "WITH sent AS ( \
                 SELECT message AS event FROM pgmq.q_events_time \
                  WHERE message->>'entity_table' = 'background_operation' \
                 UNION \
                 SELECT event_payload FROM platform.webhook_delivery \
                  WHERE event_payload->>'entity_table' = 'background_operation') \
             SELECT string_agg((event->'payload'->>'id') || ' ' || (event->>'event_type'), ',' \
                               ORDER BY (event->'payload'->>'id')::uuid) FROM sent;";
        let wanted = sql(self.db, wanted).await?;
        for kind in ["succeeded", "failed", "cancelled"] {
            if !wanted.contains(kind) {
                return Err(format!("no operation {kind}: {wanted}"));
            }
        }
        expect(
            "one event per finished operation",
            &sql(self.db, found).await?.into(),
            &wanted.into(),
        )
    }

    /// Every leg; the measured requests land in `reports`.
    pub async fn drive(
        &self,
        reports: &mut BTreeMap<String, WireReport>,
        bodies: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.in_request(reports, bodies).await?;
        self.subscribe().await?;
        self.in_background(bodies).await?;
        self.expect_events().await?;
        self.clean_up().await
    }

    /// The app clears the input of finished jobs and deletes old ones, for
    /// every organization, and leaves the ones that are not finished.
    async fn clean_up(&self) -> Result<(), String> {
        let start = |key, body| async move {
            let run = self.new_run(key).await?;
            self.start(key, &run, body).await
        };
        let done = r#"{"count":1}"#;
        let recent = start(self.api_key, done).await?;
        let cleared = start(self.api_key, done).await?;
        let old = start(self.api_key, done).await?;
        let their_old = start(self.other_org_key, done).await?;
        let failed = start(self.api_key, r#"{"mode":"refuse"}"#).await?;
        let old_failed = start(self.api_key, r#"{"mode":"refuse"}"#).await?;
        let cancelled = start(self.api_key, r#"{"mode":"crash"}"#).await?;
        let waiting = start(self.api_key, r#"{"mode":"crash"}"#).await?;
        for job in [&recent, &cleared, &old, &their_old] {
            self.wait_job(job, "status", "succeeded").await?;
        }
        for job in [&failed, &old_failed] {
            self.wait_job(job, "status", "failed").await?;
        }
        for job in [&cancelled, &waiting] {
            self.wait_job(job, "attempts || status", "1pending").await?;
        }
        self.cancel(self.api_key, &cancelled, 200).await?;

        for (job, days) in [
            (&recent, 6),
            (&cleared, 8),
            (&old, 31),
            (&their_old, 31),
            (&failed, 31),
            (&old_failed, 91),
            (&cancelled, 31),
        ] {
            sql(
                self.db,
                &format!(
                    "UPDATE platform.operation_job \
                        SET finished_at = now() - interval '{days} days' WHERE id = '{job}';"
                ),
            )
            .await?;
        }
        sql(
            self.db,
            &format!(
                "UPDATE platform.operation_job SET created_at = now() - interval '1 year', \
                 next_attempt_at = now() + interval '1 hour' WHERE id = '{waiting}';"
            ),
        )
        .await?;

        // The app does it by itself, once a minute.
        let gone = [&old, &their_old, &old_failed, &cancelled];
        let ids = gone.map(|job| format!("'{job}'")).join(",");
        let left = format!(
            "SELECT (SELECT count(*) FROM platform.operation_job WHERE id IN ({ids})) \
                  + (SELECT count(*) FROM platform.operation_cancellation WHERE job_id IN ({ids})) \
                  + (SELECT count(*) FROM platform.operation_job \
                      WHERE id IN ('{cleared}', '{failed}') AND body IS NOT NULL);"
        );
        let deadline = Instant::now() + Duration::from_secs(75);
        loop {
            let found = sql(self.db, &left).await?;
            if found == "0" {
                break;
            }
            if Instant::now() > deadline {
                return Err(format!("{found} old rows were not cleaned up"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        for job in [&recent, &waiting] {
            expect(
                "a recent or unfinished job keeps its input",
                &self.job(job, "body IS NOT NULL").await?.into(),
                &"t".into(),
            )?;
        }
        for (job, status) in [(&cleared, "succeeded"), (&failed, "failed")] {
            let operation = self.operation(self.api_key, job).await?;
            expect(
                "a cleared job's status",
                &operation["status"],
                &status.into(),
            )?;
        }
        let url = format!("{}/operations/{old}", self.base);
        let (status, body) = http("GET", &url, self.api_key, None).await;
        if status != 404 {
            return Err(format!("a deleted operation answered {status}: {body}"));
        }
        Ok(())
    }

    async fn in_request(
        &self,
        reports: &mut BTreeMap<String, WireReport>,
        bodies: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        for (op, count) in [("manual-2", 2), ("manual-10", 10)] {
            let run = self.new_run(self.api_key).await?;
            settle().await;
            let mark = self.counter.mark();
            let (status, body) = self
                .act(
                    self.api_key,
                    &run,
                    "prepare",
                    &format!(r#"{{"count":{count}}}"#),
                )
                .await;
            settle().await;
            if status != 200 {
                return Err(format!("prepare answered {status}: {body}"));
            }
            reports.insert(op.to_string(), self.counter.since(mark));
            let record = json(&body)?["data"].clone();
            expect(
                "the run is finished",
                &record["run_status"],
                &"Calculated".into(),
            )?;
            expect("the total", &record["total"], &count.into())?;
            let slips = record["slips"].as_array().map_or(0, Vec::len);
            let lines = record["slips"][0]["lines"].as_array().map_or(0, Vec::len);
            if slips != count || lines != 2 {
                return Err(format!(
                    "{count} slips of 2 lines, got {slips} of {lines}: {body}"
                ));
            }
            expect(
                "the taxes",
                &self.taxes(&run).await?.into(),
                &count.to_string().into(),
            )?;
            let settled = sql(
                self.db,
                &format!(
                    "SELECT count(*) FROM time.tax WHERE run_id = '{run}' AND label = 'settled';"
                ),
            )
            .await?;
            expect(
                "the generated op ran in the body",
                &settled.into(),
                &"1".into(),
            )?;
            bodies.insert(op.to_string(), body);
        }

        // An `Err` after the bulk create, and a bulk item that violates its
        // foreign key: the transition and every row roll back.
        for (mode, status) in [("refuse", 422), ("crash", 500), ("bad-item", 422)] {
            let run = self.new_run(self.api_key).await?;
            let body = format!(r#"{{"mode":"{mode}"}}"#);
            let (found, answer) = self.act(self.api_key, &run, "prepare", &body).await;
            if found != status {
                return Err(format!("`{mode}` answered {found}, not {status}: {answer}"));
            }
            expect(
                &format!("`{mode}` keeps no tax"),
                &self.taxes(&run).await?.into(),
                &"0".into(),
            )?;
            let record = self.run(self.api_key, &run).await?;
            expect(
                &format!("`{mode}` keeps the state"),
                &record["run_status"],
                &"Draft".into(),
            )?;
            expect(
                &format!("`{mode}` keeps the version"),
                &record["lock_version"],
                &1.into(),
            )?;
            bodies.insert(format!("manual {mode}"), with_status(found, &answer));
        }

        // The declared transition is the machine's: a finished run cannot be
        // prepared again. Another organization's run is not found.
        let run = self.new_run(self.api_key).await?;
        let (status, body) = self.act(self.other_org_key, &run, "prepare", "{}").await;
        if status != 404 {
            return Err(format!(
                "another organization's prepare answered {status}: {body}"
            ));
        }
        self.act(self.api_key, &run, "prepare", "{}").await;
        let (status, body) = self.act(self.api_key, &run, "prepare", "{}").await;
        if status != 409 {
            return Err(format!("a second prepare answered {status}: {body}"));
        }
        expect(
            "one preparation's taxes",
            &self.taxes(&run).await?.into(),
            &"2".into(),
        )
    }

    async fn in_background(&self, bodies: &mut BTreeMap<String, String>) -> Result<(), String> {
        // Two organizations at the same time: each run gets its own rows, and
        // neither organization sees the other's.
        let (ours, theirs) = (
            self.new_run(self.api_key).await?,
            self.new_run(self.other_org_key).await?,
        );
        let (our_job, their_job) = tokio::join!(
            self.start(self.api_key, &ours, r#"{"count":3,"mode":"slow"}"#),
            self.start(self.other_org_key, &theirs, r#"{"count":5,"mode":"slow"}"#),
        );
        let (our_job, their_job) = (our_job?, their_job?);
        let running = self.operation(self.api_key, &our_job).await?;
        let state = running["status"].as_str().unwrap_or_default();
        if !["pending", "running"].contains(&state) {
            return Err(format!("a slow run is not finished yet: {running}"));
        }
        self.wait_job(&our_job, "status", "succeeded").await?;
        self.wait_job(&their_job, "status", "succeeded").await?;
        for (key, run, count) in [(self.api_key, &ours, 3), (self.other_org_key, &theirs, 5)] {
            let record = self.run(key, run).await?;
            expect(
                "the background state",
                &record["run_status"],
                &"Calculated".into(),
            )?;
            expect("the background total", &record["total"], &count.into())?;
            expect(
                "its taxes",
                &self.taxes(run).await?.into(),
                &count.to_string().into(),
            )?;
            bodies.insert(format!("background {count}"), record.to_string());
        }
        let orgs = sql(
            self.db,
            &format!(
                "SELECT count(*) FROM time.tax t JOIN time.run r ON r.id = t.run_id \
                 WHERE t.platform_organization_id <> r.platform_organization_id \
                   AND r.id IN ('{ours}', '{theirs}');"
            ),
        )
        .await?;
        expect("no row crosses organizations", &orgs.into(), &"0".into())?;
        let url = format!("{}/run/{theirs}", self.base);
        let (status, body) = http("GET", &url, self.api_key, None).await;
        if status != 404 {
            return Err(format!(
                "the other organization's run answered {status}: {body}"
            ));
        }

        // Its status says so, points at the record, and is the
        // organization's own.
        let done = self.operation(self.api_key, &our_job).await?;
        expect("the status", &done["status"], &"succeeded".into())?;
        expect("its error", &done["error"], &serde_json::Value::Null)?;
        let record_url = done["record_url"].as_str().unwrap_or_default();
        if !record_url.ends_with(&format!("/run/{ours}")) || done["finished_at"].is_null() {
            return Err(format!("the finished operation: {done}"));
        }
        let url = format!("{}/operations/{their_job}", self.base);
        let (status, body) = http("GET", &url, self.api_key, None).await;
        if status != 404 {
            return Err(format!(
                "the other organization's operation answered {status}: {body}"
            ));
        }

        // A finished job is not claimed again (a redelivered message).
        let again = sql(
            self.db,
            &format!(
                "SELECT coalesce(platform.claim_operation_job('{our_job}', 60)::text, 'none');"
            ),
        )
        .await?;
        expect(
            "a second delivery finds nothing",
            &again.into(),
            &"none".into(),
        )?;

        // The lease runs out while the run is still working: nothing else can
        // claim the job (the poll tries, and so does this), and it commits once.
        let run = self.new_run(self.api_key).await?;
        let job = self
            .start(self.api_key, &run, r#"{"count":4,"mode":"slow"}"#)
            .await?;
        self.wait_job(&job, "status", "running").await?;
        sql(
            self.db,
            &format!("UPDATE platform.operation_job SET lease_until = now() - interval '1 second' WHERE id = '{job}';"),
        )
        .await?;
        expect(
            "a second claim of a live run",
            &sql(
                self.db,
                &format!(
                    "SELECT coalesce(platform.claim_operation_job('{job}', 60)::text, 'none');"
                ),
            )
            .await?
            .into(),
            &"none".into(),
        )?;
        self.wait_job(&job, "status", "succeeded").await?;
        expect(
            "one run",
            &self.job(&job, "attempts").await?.into(),
            &"1".into(),
        )?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        expect("one commit", &self.taxes(&run).await?.into(), &"4".into())?;

        // A business refusal is final and says why.
        let run = self.new_run(self.api_key).await?;
        let job = self
            .start(self.api_key, &run, r#"{"mode":"refuse"}"#)
            .await?;
        self.expect_failed(&run, &job, "the run has no hours")
            .await?;
        expect(
            "one attempt",
            &self.job(&job, "attempts").await?.into(),
            &"1".into(),
        )?;

        // A crash is retried, then recorded without its internal detail.
        let run = self.new_run(self.api_key).await?;
        let job = self
            .start(self.api_key, &run, r#"{"mode":"crash"}"#)
            .await?;
        for attempt in 1..3 {
            self.wait_job(&job, "attempts || status", &format!("{attempt}pending"))
                .await?;
            let record = self.run(self.api_key, &run).await?;
            expect(
                "a retry leaves the state",
                &record["run_status"],
                &"Calculating".into(),
            )?;
            self.make_due(&job).await?;
        }
        self.expect_failed(&run, &job, "failed 3 times").await?;
        let record = self.run(self.api_key, &run).await?;
        if record.to_string().contains("secret detail") {
            return Err(format!("the internal error leaked: {record}"));
        }

        self.cancelling().await?;

        // The last attempt's process died: its lease ran out, so the job is
        // recorded as failed and the body does not run a fourth time.
        let run = self.new_run(self.api_key).await?;
        let job = self
            .start(self.api_key, &run, r#"{"mode":"crash"}"#)
            .await?;
        self.wait_job(&job, "status", "pending").await?;
        sql(
            self.db,
            &format!(
                "UPDATE platform.operation_job SET status = 'running', attempts = 3, \
                 lease_until = now() - interval '1 second' WHERE id = '{job}';"
            ),
        )
        .await?;
        self.expect_failed(&run, &job, "interrupted").await?;

        // The key is revoked between two attempts: the body does not run
        // again, and the record still learns why.
        let key = sql(
            self.db,
            "SELECT public.create_api_key('00000000-0000-0000-0000-000000000001'::uuid, 'short-lived', \
             '[{\"entity_type\":\"*\",\"entity_id\":\"*\",\"action\":\"*\"}]'::jsonb)::text;",
        )
        .await?;
        let key = json(&key)?["key"].as_str().unwrap_or_default().to_string();
        let run = self.new_run(&key).await?;
        let job = self.start(&key, &run, r#"{"mode":"crash"}"#).await?;
        self.wait_job(&job, "status", "pending").await?;
        sql(
            self.db,
            "UPDATE api_keys_private.api_keys SET is_active = false WHERE name = 'short-lived';",
        )
        .await?;
        self.make_due(&job).await?;
        self.expect_failed(&run, &job, "no longer valid").await?;

        // A logged-in member's job runs as that member; a role change between
        // two attempts ends the session it was started with.
        let run = self.new_run(self.member_jwt).await?;
        let job = self.start(self.member_jwt, &run, r#"{"count":2}"#).await?;
        self.wait_job(&job, "status", "succeeded").await?;
        expect(
            "the job ran as the member",
            &self.job(&job, "user_id || ' ' || role").await?.into(),
            &format!("{} member", self.member).into(),
        )?;
        let run = self.new_run(self.member_jwt).await?;
        let job = self
            .start(self.member_jwt, &run, r#"{"mode":"crash"}"#)
            .await?;
        self.wait_job(&job, "status", "pending").await?;
        sql(
            self.db,
            &format!(
                "UPDATE basejump.account_user SET account_role = 'owner' WHERE user_id = '{}';",
                self.member
            ),
        )
        .await?;
        self.make_due(&job).await?;
        self.expect_failed(&run, &job, "no longer valid").await
    }
}
