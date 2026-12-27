-- Price-only dollar gain vs the prior close, stored next to day_pct at snapshot time,
-- so the daily view can show "+$X today" without re-deriving it from flows.
ALTER TABLE portfolio_history ADD COLUMN day_gain NUMERIC(18,4);

