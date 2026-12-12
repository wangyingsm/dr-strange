/*
 * End-to-end test of drsg_replay: a real `drsg serve` relaying to a stub
 * provider, with a tool recorded and then replayed. Reads $DRSG_REPLAY_URL
 * (set by run.sh). Exits non-zero on any failed assertion.
 */
#include "drsg.h"

#include <curl/curl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures = 0;

#define CHECK(cond, msg)                              \
    do {                                              \
        if (!(cond)) {                                \
            fprintf(stderr, "FAIL: %s\n", (msg));     \
            failures++;                               \
        }                                             \
    } while (0)

static size_t discard(char *ptr, size_t size, size_t nmemb, void *ud) {
    (void)ptr;
    (void)ud;
    return size * nmemb;
}

/* POST a chat completion with messages (a JSON array literal) to base. */
static void ask_with(const char *base, const char *messages) {
    char url[512], body[2048];
    snprintf(url, sizeof url, "%s/v1/chat/completions", base);
    snprintf(body, sizeof body, "{\"model\":\"m\",\"messages\":%s}", messages);
    CURL *h = curl_easy_init();
    struct curl_slist *hdr = curl_slist_append(NULL, "Content-Type: application/json");
    curl_easy_setopt(h, CURLOPT_URL, url);
    curl_easy_setopt(h, CURLOPT_HTTPHEADER, hdr);
    curl_easy_setopt(h, CURLOPT_POSTFIELDS, body);
    curl_easy_setopt(h, CURLOPT_WRITEFUNCTION, discard);
    CHECK(curl_easy_perform(h) == CURLE_OK, "ask reached drsg");
    curl_slist_free_all(hdr);
    curl_easy_cleanup(h);
}

static void ask(drsg_replay *r, const char *policy) {
    char *base = drsg_replay_base_url(r, policy, "openai");
    ask_with(base, "[{\"role\":\"user\",\"content\":\"read a\"}]");
    free(base);
}

/* The tool: records the paths it ran for, answers {path, text: "A!"}. */
static struct json_object *read_file(struct json_object *args, void *userdata, drsg_error *err) {
    (void)err;
    struct json_object *p = NULL;
    json_object_object_get_ex(args, "path", &p);
    strcat((char *)userdata, json_object_get_string(p));
    struct json_object *out = json_object_new_object();
    json_object_object_add(out, "path", json_object_get(p));
    json_object_object_add(out, "text", json_object_new_string("A!"));
    return out;
}

static struct json_object *must_not_run(struct json_object *args, void *userdata, drsg_error *err) {
    (void)args;
    (void)userdata;
    (void)err;
    CHECK(0, "a replayed tool ran");
    return NULL;
}

static struct json_object *path_args(const char *path) {
    struct json_object *a = json_object_new_object();
    json_object_object_add(a, "path", json_object_new_string(path));
    return a;
}

/* tool on {path}; returns the result's text field, or the string, or "" . */
static const char *call(drsg_replay *r, const drsg_tool *tool, const char *path,
                        drsg_error *err, char *keep, size_t n) {
    struct json_object *args = path_args(path);
    struct json_object *res = drsg_replay_tool(r, tool, args, err);
    struct json_object *t = NULL;
    const char *s = !res ? "" : json_object_is_type(res, json_type_string)
            ? json_object_get_string(res)
            : json_object_object_get_ex(res, "text", &t) ? json_object_get_string(t) : "";
    snprintf(keep, n, "%s", s);
    json_object_put(res);
    json_object_put(args);
    return keep;
}

static void recorded_then_replayed(const char *base) {
    drsg_replay *r = drsg_replay_new(base, "sdk-c");
    drsg_error err;
    char ran[16] = "", got[64];
    drsg_tool read = {"fs", "read", read_file, ran};

    CHECK(drsg_replay_run_begin(r, "reads-a", &err) == 0, err.message);
    ask(r, "record");
    CHECK(strcmp(call(r, &read, "a", &err, got, sizeof got), "A!") == 0, "recorded result");
    CHECK(drsg_replay_run_end(r, &err) == 0, err.message);
    CHECK(strcmp(ran, "a") == 0, "record ran the tool");

    ask(r, "replay");
    CHECK(strcmp(call(r, &read, "a", &err, got, sizeof got), "A!") == 0, "replayed result");
    CHECK(strcmp(ran, "a") == 0, "a replay did not run the tool");

    ask(r, "strict");
    call(r, &read, "b", &err, got, sizeof got);
    CHECK(err.code == DRSG_TOOL_REFUSED_CODE, "strict refuses an unrecorded call");

    ask(r, "replay");
    CHECK(strcmp(call(r, &read, "b", &err, got, sizeof got), "A!") == 0, "replay runs the unrecorded");
    CHECK(strcmp(ran, "ab") == 0, "and ran it");
    drsg_replay_free(r);
}

static void derived_is_the_text_shown(const char *base) {
    drsg_replay *r = drsg_replay_new(base, "sdk-c-derived");
    drsg_error err;
    char got[64];
    char *record = drsg_replay_base_url(r, "record", "openai");
    ask_with(record, "[{\"role\":\"user\",\"content\":\"read a\"}]");
    ask_with(record,
             "[{\"role\":\"user\",\"content\":\"read a\"},"
             "{\"role\":\"assistant\",\"content\":null,\"tool_calls\":[{\"id\":\"call_1\","
             "\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":"
             "\"{\\\"path\\\": \\\"a\\\"}\"}}]},"
             "{\"role\":\"tool\",\"tool_call_id\":\"call_1\",\"content\":\"A, as shown\"}]");
    free(record);
    ask(r, "replay");
    drsg_tool read = {"fs", "read", must_not_run, NULL};
    CHECK(strcmp(call(r, &read, "a", &err, got, sizeof got), "A, as shown") == 0, "derived text");
    drsg_replay_free(r);
}

static void base_url_names_plane_policy_and_api(void) {
    drsg_replay *r = drsg_replay_new("http://127.0.0.1:7700/", "my agent");
    char *url = drsg_replay_base_url(r, "pin:run 1", "anthropic");
    CHECK(url && strcmp(url, "http://127.0.0.1:7700/replay/my%20agent/pin:run%201/anthropic") == 0,
          "base url");
    free(url);
    drsg_replay_free(r);
}

int main(void) {
    const char *base = getenv("DRSG_REPLAY_URL");
    if (!base) {
        fprintf(stderr, "DRSG_REPLAY_URL not set; run via test/run.sh\n");
        return 2;
    }
    recorded_then_replayed(base);
    derived_is_the_text_shown(base);
    base_url_names_plane_policy_and_api();
    if (failures) {
        fprintf(stderr, "%d replay check(s) failed\n", failures);
        return 1;
    }
    printf("replay e2e: all checks passed\n");
    return 0;
}
