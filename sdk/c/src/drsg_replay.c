/* Record and replay through `drsg serve`'s replay routes. */
#include "drsg.h"
#include "drsg_internal.h"

#include <curl/curl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct drsg_replay {
    drsg_client *client;
    char *root;
};

/* s percent-escaped for one path segment, ':' kept; malloc'd. */
static char *segment(const char *s, int keep_colon) {
    char *escaped = curl_easy_escape(NULL, s, 0);
    if (!escaped) {
        return NULL;
    }
    char *out = malloc(strlen(escaped) + 1);
    if (out) {
        char *w = out;
        for (const char *p = escaped; *p; p++) {
            if (keep_colon && strncmp(p, "%3A", 3) == 0) {
                *w++ = ':';
                p += 2;
            } else {
                *w++ = *p;
            }
        }
        *w = '\0';
    }
    curl_free(escaped);
    return out;
}

drsg_replay *drsg_replay_new(const char *base_url, const char *plane) {
    drsg_replay *r = calloc(1, sizeof *r);
    if (!r) {
        return NULL;
    }
    r->client = drsg_client_new(base_url, "");
    char *p = segment(plane, 0);
    if (r->client && p) {
        size_t n = strlen(p) + sizeof "/replay/";
        r->root = malloc(n);
        if (r->root) {
            snprintf(r->root, n, "/replay/%s", p);
        }
    }
    free(p);
    if (!r->client || !r->root) {
        drsg_replay_free(r);
        return NULL;
    }
    return r;
}

void drsg_replay_free(drsg_replay *r) {
    if (!r) {
        return;
    }
    drsg_client_free(r->client);
    free(r->root);
    free(r);
}

/* root + "/" + a + ("/" + b); malloc'd. */
static char *path(const drsg_replay *r, const char *a, const char *b) {
    size_t n = strlen(r->root) + strlen(a) + (b ? strlen(b) : 0) + 3;
    char *out = malloc(n);
    if (out) {
        snprintf(out, n, "%s/%s%s%s", r->root, a, b ? "/" : "", b ? b : "");
    }
    return out;
}

char *drsg_replay_base_url(const drsg_replay *r, const char *policy, const char *api) {
    char *p = segment(policy, 1);
    char *a = segment(api, 0);
    char *tail = p && a ? path(r, p, a) : NULL;
    char *out = NULL;
    if (tail) {
        const char *base = drsg__base_url(r->client);
        size_t n = strlen(base) + strlen(tail) + 1;
        out = malloc(n);
        if (out) {
            snprintf(out, n, "%s%s", base, tail);
        }
    }
    free(p);
    free(a);
    free(tail);
    return out;
}

static int post(drsg_replay *r, const char *to, struct json_object *body,
                struct json_object **out, drsg_error *err) {
    if (!to) {
        snprintf(err->message, sizeof err->message, "out of memory");
        err->code = DRSG_TRANSPORT_ERROR_CODE;
        return -1;
    }
    return drsg__post(r->client, to, body, out, err);
}

static int run_post(drsg_replay *r, char *to, drsg_error *err) {
    struct json_object *body = json_object_new_object();
    struct json_object *out = NULL;
    int rc = post(r, to, body, &out, err);
    json_object_put(out);
    json_object_put(body);
    free(to);
    return rc;
}

int drsg_replay_run_begin(drsg_replay *r, const char *name, drsg_error *err) {
    char *n = segment(name, 0);
    char *to = n ? path(r, "run", n) : NULL;
    free(n);
    return run_post(r, to, err);
}

int drsg_replay_run_end(drsg_replay *r, drsg_error *err) {
    return run_post(r, path(r, "run", NULL), err);
}

/* The text of an MCP result's text parts, as a JSON string. */
static struct json_object *text_of(struct json_object *result) {
    struct json_object *content = NULL;
    size_t cap = 1, len = 0;
    char *text = calloc(1, cap);
    if (!text) {
        return NULL;
    }
    if (json_object_object_get_ex(result, "content", &content)
            && json_object_is_type(content, json_type_array)) {
        for (size_t i = 0; i < json_object_array_length(content); i++) {
            struct json_object *part = json_object_array_get_idx(content, i);
            struct json_object *type = NULL, *t = NULL;
            if (!json_object_object_get_ex(part, "type", &type)
                    || strcmp(json_object_get_string(type), "text") != 0
                    || !json_object_object_get_ex(part, "text", &t)) {
                continue;
            }
            const char *s = json_object_get_string(t);
            size_t add = strlen(s) + (len ? 1 : 0);
            char *grown = realloc(text, cap + add);
            if (!grown) {
                free(text);
                return NULL;
            }
            text = grown;
            cap += add;
            if (len) {
                text[len++] = '\n';
            }
            memcpy(text + len, s, strlen(s) + 1);
            len += strlen(s);
        }
    }
    struct json_object *out = json_object_new_string(text);
    free(text);
    return out;
}

struct json_object *drsg_replay_tool(drsg_replay *r, const drsg_tool *tool,
                                     struct json_object *args, drsg_error *err) {
    err->code = 0;
    err->message[0] = '\0';
    char *s = segment(tool->server, 0);
    char *to = s ? path(r, "tool", s) : NULL;
    free(s);

    struct json_object *call = json_object_new_object();
    json_object_object_add(call, "op", json_object_new_string("call"));
    json_object_object_add(call, "tool", json_object_new_string(tool->name));
    json_object_object_add(call, "arguments", args ? json_object_get(args) : json_object_new_object());
    struct json_object *decided = NULL;
    struct json_object *result = NULL;
    if (post(r, to, call, &decided, err) != 0) {
        goto done;
    }
    struct json_object *action = NULL, *field = NULL;
    const char *act = json_object_object_get_ex(decided, "action", &action)
            ? json_object_get_string(action) : "";
    if (strcmp(act, "serve") == 0) {
        struct json_object *recorded = NULL;
        json_object_object_get_ex(decided, "recorded", &recorded);
        int derived = json_object_object_get_ex(decided, "derived", &field)
                && json_object_get_boolean(field);
        result = derived ? text_of(recorded) : json_object_get(recorded);
        goto done;
    }
    if (strcmp(act, "refuse") == 0) {
        err->code = DRSG_TOOL_REFUSED_CODE;
        snprintf(err->message, sizeof err->message, "%s",
                 json_object_object_get_ex(decided, "why", &field)
                 ? json_object_get_string(field) : "refused");
        goto done;
    }
    result = tool->fn(args, tool->userdata, err);
    struct json_object *ticket = NULL;
    if (result && json_object_object_get_ex(decided, "ticket", &ticket) && ticket) {
        struct json_object *kept = json_object_new_object();
        json_object_object_add(kept, "op", json_object_new_string("result"));
        json_object_object_add(kept, "ticket", json_object_get(ticket));
        json_object_object_add(kept, "tool", json_object_new_string(tool->name));
        struct json_object *a = NULL;
        json_object_object_get_ex(call, "arguments", &a);
        json_object_object_add(kept, "arguments", json_object_get(a));
        json_object_object_add(kept, "result", json_object_get(result));
        struct json_object *ack = NULL;
        if (post(r, to, kept, &ack, err) != 0) {
            json_object_put(result);
            result = NULL;
        }
        json_object_put(ack);
        json_object_put(kept);
    }
done:
    json_object_put(decided);
    json_object_put(call);
    free(to);
    return result;
}
