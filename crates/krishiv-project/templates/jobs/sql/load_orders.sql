-- Orders that count as revenue: one row per order, cancelled ones left out.
CREATE OR REPLACE TABLE workspace.sales.orders AS
SELECT DISTINCT order_id, customer, order_date, amount
FROM workspace.sales.raw_orders
WHERE status <> 'cancelled';
