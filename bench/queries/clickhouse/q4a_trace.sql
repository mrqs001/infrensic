-- Q4a. One trace by its ID, over everything retained.
SELECT trace_id, span_id, name
FROM spans
WHERE tenant = {tenant:String} AND trace_id = {trace_id:String}
