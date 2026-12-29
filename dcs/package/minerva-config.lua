-- Configuration of the Minerva adapter. Read when a mission starts, but a server
-- that is already running keeps its address until DCS is restarted.

-- Where the gRPC server listens. Without this line it can only be reached from
-- this PC. It has no authentication: whoever can reach it can command units.
-- listen_address = "0.0.0.0:50051"

-- Where Prometheus can read metrics, at http://<address>/metrics. This is the
-- address without this line; change it if another program or DCS server on this PC
-- has the port. No authentication here either, so keep it on this PC if you can.
-- metrics_address = "127.0.0.1:9464"
