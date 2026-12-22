-- Every rate of one worker, in another domain's schema (issue #1115).
SELECT r.worker, r.hourly
FROM core.rate r
WHERE r.worker = :worker
ORDER BY r.hourly;
