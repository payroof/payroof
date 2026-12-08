-- The delivery worker looks for due deliveries every second, and every committed block
-- looks for a chain's unconfirmed transfers. Both scanned their whole table before.
CREATE INDEX delivery_due ON webhook_deliveries(next_attempt_at) WHERE sent_at IS NULL AND failed_at IS NULL;
CREATE INDEX transfer_pending ON transfers(chain,state,block_height);
