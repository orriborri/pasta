# Search Filtering

## Purpose

Apply source, participant, and date filters around the knowledge-base hybrid
search so requested result counts are honored, through a single search entry
point (`kb_query::search`).

## Requirements

### Requirement: Filter before the limit
`hybrid_search` takes no filter arguments, so `kb_query::search` SHALL fetch a
pool of candidates, apply source, participant, and date filters, and grow the
pool until `limit` hits match, the indexes run out, or the pool cap is reached.

#### Scenario: Search with source filter and limit of 10
- **WHEN** a user searches with `source=slack` and `limit=10`
- **THEN** `kb_query::search` returns up to 10 Slack hits, even when higher-ranked hits from other sources fill the first pool

#### Scenario: Search with after-date filter
- **WHEN** a user searches with `created_after=2026-01-01` and `limit=5`
- **THEN** results are filtered to records created on or after 2026-01-01 before taking up to 5

### Requirement: Vector failure is flagged, never silent
When the query cannot be embedded or the vector index cannot be searched, the
system SHALL return full-text hits with a `degraded` reason saying what failed.

#### Scenario: Embedding service is down
- **WHEN** an agent calls `search_knowledge` while the embedder is unreachable
- **THEN** the response holds full-text hits and a `degraded` field naming the failure

### Requirement: Single search entry point
The system SHALL expose one search entry point (`kb_query::search`). The MCP
`search_knowledge` tool, `kb search`, `kb serve`'s `/search` endpoint and the
daemon's `crates/backend/src/kb_search.rs` all use it. A search that fails
outright is an error status on `/search`, never an empty result.

#### Scenario: MCP search goes through the single path
- **WHEN** an agent calls `search_knowledge` with a source filter
- **THEN** it is served by `kb_query::search`
