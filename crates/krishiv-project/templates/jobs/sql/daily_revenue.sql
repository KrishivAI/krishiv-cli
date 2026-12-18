CREATE OR REPLACE TABLE workspace.sales.daily_revenue AS
SELECT order_date, count(*) AS orders, sum(amount) AS revenue
FROM workspace.sales.orders
GROUP BY order_date;
