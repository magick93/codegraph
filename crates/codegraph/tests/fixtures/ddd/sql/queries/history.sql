-- Employment terms and pay rates that overlap a period, for one worker
-- (DD10 fixture, pherolang#505). `refers` features are junction tables in
-- the schema codegraph derives (`employment_worker`, …).
WITH worker_history AS (
    SELECT
        et.effective_from,
        et.effective_to,
        pr.hourly_rate
    FROM crew.employment e
    JOIN crew.employment_worker ew ON ew.employment_id = e.id
    JOIN crew.worker w ON w.id = ew.worker_id
    JOIN crew.employment_terms_employment ete ON ete.employment_id = e.id
    JOIN crew.employment_terms et ON et.id = ete.employment_terms_id
    JOIN crew.pay_rate_employment pre ON pre.employment_id = e.id
    JOIN crew.pay_rate pr ON pr.id = pre.pay_rate_id
    WHERE w.worker_no = :workerId
)
SELECT effective_from, effective_to, hourly_rate
FROM worker_history
WHERE effective_from < :periodEnd
  AND (effective_to IS NULL OR effective_to > :periodStart)
ORDER BY effective_from;
