CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    title TEXT NOT NULL,
    label TEXT NOT NULL,
    origin TEXT NOT NULL,
    updated_ns INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    turn INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS recent_sessions ON sessions(workspace,updated_ns DESC);
CREATE TABLE IF NOT EXISTS events (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    turn INTEGER NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL,
    PRIMARY KEY(session_id,seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS turn_events ON events(session_id,kind,turn);
CREATE TABLE IF NOT EXISTS inferences (
    id INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn INTEGER NOT NULL,
    agent TEXT NOT NULL,
    request_seq INTEGER,
    input_tokens INTEGER,
    output_tokens INTEGER,
    reasoning_tokens INTEGER,
    reasoning TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS turn_inferences ON inferences(session_id,turn);
CREATE UNIQUE INDEX IF NOT EXISTS request_usage ON inferences(session_id,request_seq);
CREATE VIEW IF NOT EXISTS turns AS
    SELECT p.session_id, p.turn, json_extract(p.data,'$.mode') AS mode,
           json_extract(p.data,'$.prompt') AS prompt,
           json_extract(c.data,'$.answer') AS answer,
           json_extract(c.data,'$.completion') AS completion
    FROM events p LEFT JOIN events c
    ON c.session_id=p.session_id AND c.turn=p.turn AND c.kind='complete'
    WHERE p.kind='prompt';
-- Repeated system prompts, tool definitions and history messages are stored
-- once. The lookup key is only an accelerator. Equality always checks data.
CREATE TABLE IF NOT EXISTS fragments (
    id INTEGER PRIMARY KEY,
    lookup INTEGER NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS fragment_lookup ON fragments(lookup);
CREATE TABLE IF NOT EXISTS requests (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    turn INTEGER NOT NULL,
    agent TEXT NOT NULL,
    origin TEXT NOT NULL,
    path TEXT NOT NULL,
    started_ns INTEGER NOT NULL,
    body TEXT NOT NULL,
    images_omitted INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'incomplete',
    status INTEGER,
    stream INTEGER,
    elapsed_us INTEGER,
    truncated INTEGER,
    response_zlib BLOB,
    PRIMARY KEY(session_id,seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS request_metrics (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    queue_us INTEGER NOT NULL,
    first_output_us INTEGER,
    cached_tokens INTEGER,
    PRIMARY KEY(session_id,seq),
    FOREIGN KEY(session_id,seq) REFERENCES requests(session_id,seq) ON DELETE CASCADE ON UPDATE CASCADE
) WITHOUT ROWID;
