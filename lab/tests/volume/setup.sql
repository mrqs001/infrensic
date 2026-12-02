CREATE DATABASE volume;
CREATE TABLE volume.voids (k UInt64) ENGINE=Memory;
-- A request chosen from the recording for one pipeline lane of the calibrated hour.
CREATE TABLE volume.seed (signal String, lane UInt16, old_k UInt64, idx UInt32, rows UInt32) ENGINE=Memory;
