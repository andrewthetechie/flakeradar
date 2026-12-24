-- The upload's trace context for the Report processor (issue 433).
--
-- One nullable column holds the traceparent of the upload that stored the
-- Report, when that trace was sampled and the Report can be linked to it.
-- NULL means no link.

ALTER TABLE public.reports ADD COLUMN trace_context text;
