// Settings of the mobile build.

/**
 * The compute server the app starts with, from `EXPO_PUBLIC_STUTTER_SERVER_URL` at build time.
 * There is no default: on a phone a loopback address is the phone itself, so without the variable
 * the user enters the server's address. Metro inlines the variable only when it is read by its
 * full name.
 */
export const INITIAL_SERVER_URL = process.env.EXPO_PUBLIC_STUTTER_SERVER_URL?.trim() ?? "";
