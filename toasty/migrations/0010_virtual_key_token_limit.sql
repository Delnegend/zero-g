ALTER TABLE "virtual_keys" ADD COLUMN "tokens_used" BIGINT NOT NULL DEFAULT 0;
-- #[toasty::breakpoint]
ALTER TABLE "virtual_keys" ADD COLUMN "token_limit" BIGINT;
-- #[toasty::breakpoint]
ALTER TABLE "virtual_keys" ADD COLUMN "tokens_window_start" BIGINT;
-- #[toasty::breakpoint]
ALTER TABLE "virtual_keys" ADD COLUMN "token_limit_window_secs" BIGINT;
