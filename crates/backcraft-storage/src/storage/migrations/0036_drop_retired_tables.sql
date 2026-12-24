-- Drop retired research-evidence, dataset-derivation, and OAuth public-client tables.
-- Column drop precedes table drop because plans.evidence_snapshot_id references evidence_snapshots(id).
ALTER TABLE plans DROP COLUMN evidence_snapshot_id;
DROP TABLE evidence_snapshot_members;
DROP TABLE evidence_snapshots;
DROP TABLE evidence_version_markets;
DROP TABLE evidence_version_sources;
DROP TABLE evidence_versions;
DROP TABLE dataset_observation_constituents;
DROP TABLE observation_constituents;
DROP TABLE dataset_derivations;
DROP TABLE oauth_public_clients;
