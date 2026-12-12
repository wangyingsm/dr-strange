/* Shared between the C client's own sources; not installed. */
#ifndef DRSG_INTERNAL_H
#define DRSG_INTERNAL_H

#include "drsg.h"

/* POST body as JSON to the server's path; *out is the owned answer (NULL for an empty one). */
int drsg__post(drsg_client *c, const char *path, struct json_object *body,
               struct json_object **out, drsg_error *err);

/* The client's base URL, without a trailing slash. */
const char *drsg__base_url(const drsg_client *c);

#endif
