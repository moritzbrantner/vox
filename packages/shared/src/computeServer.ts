// Where a compute server listens unless its operator says otherwise.
export const DEFAULT_COMPUTE_SERVER_PORT = 8787;

/** A compute server started with its defaults, seen from the same machine. */
export const LOCAL_COMPUTE_SERVER_URL = `http://127.0.0.1:${DEFAULT_COMPUTE_SERVER_PORT}`;
