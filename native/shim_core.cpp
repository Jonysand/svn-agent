#include "shim_internal.h"
#include <apr_md5.h>
#include <locale.h>
#include <atomic>
#include <chrono>
#include <mutex>
#include <thread>

std::once_flag &sh_init_flag() {
    static std::once_flag flag;
    return flag;
}

std::mutex &global_open_mutex() {
    static std::mutex m;
    return m;
}

char *sh_format_err(svn_error_t *err) {
    if (!err) return nullptr;
    std::string s;
    for (svn_error_t *e = err; e; e = e->child) {
        if (!s.empty()) s += " | ";
        if (e->message) s += e->message;
        else {
            char num[64];
            snprintf(num, sizeof(num), "apr_err=%d", e->apr_err);
            s += num;
        }
    }
    int code = err->apr_err;
    char prefix[64];
    snprintf(prefix, sizeof(prefix), "[E%d] ", code);
    std::string full = std::string(prefix) + s;
    svn_error_clear(err);
    return sh_dup_cstr(full.c_str());
}

char *sh_dup_cstr(const char *s) {
    if (!s) return nullptr;
    size_t n = strlen(s);
    char *p = (char *)malloc(n + 1);
    memcpy(p, s, n + 1);
    return p;
}

char *sh_dup_buf(const char *data, size_t len, size_t *out_len) {
    char *p = (char *)malloc(len + 1);
    if (len > 0 && data) memcpy(p, data, len);
    p[len] = '\0';
    if (out_len) *out_len = len;
    return p;
}

SHIM_EXPORT char *shim_canonicalize_uri(const char *uri) {
    if (!uri || !*uri) return nullptr;
    apr_pool_t *pool = svn_pool_create(NULL);
    const char *cu = NULL;
    svn_error_t *err = svn_uri_canonicalize_safe(&cu, NULL, uri, pool, pool);
    if (err) {
        svn_error_clear(err);
        const char *plain = svn_uri_canonicalize(uri, pool);
        cu = (plain && svn_uri_is_canonical(plain, pool)) ? plain : uri;
    }
    char *out = sh_dup_cstr(cu);
    svn_pool_destroy(pool);
    return out;
}

void sh_make_opt_rev(svn_opt_revision_t *r, svn_revnum_t revnum, bool head_if_invalid) {
    memset(r, 0, sizeof(*r));
    if (revnum >= 0) {
        r->kind = svn_opt_revision_number;
        r->value.number = revnum;
    } else {
        r->kind = head_if_invalid ? svn_opt_revision_head : svn_opt_revision_unspecified;
    }
}

const char *sh_hash_str(apr_hash_t *h, const char *key) {
    if (!h) return NULL;
    svn_string_t *v = (svn_string_t *)apr_hash_get(h, key, APR_HASH_KEY_STRING);
    return (v && v->data) ? v->data : NULL;
}

static std::string sh_ensure_utf8(const char *in) {
    if (!in) return std::string();
    size_t n = strlen(in);
    if (n == 0) return std::string();
#ifdef _WIN32
    int wlen = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, in, (int)n, NULL, 0);
    if (wlen > 0) return std::string(in, n);
    wlen = MultiByteToWideChar(936, 0, in, (int)n, NULL, 0);
    if (wlen <= 0) {
        wlen = MultiByteToWideChar(CP_ACP, 0, in, (int)n, NULL, 0);
        if (wlen <= 0) return std::string(in, n);
        std::vector<wchar_t> wbuf(wlen);
        MultiByteToWideChar(CP_ACP, 0, in, (int)n, wbuf.data(), wlen);
        int ulen = WideCharToMultiByte(CP_UTF8, 0, wbuf.data(), wlen, NULL, 0, NULL, NULL);
        std::string out(ulen, '\0');
        WideCharToMultiByte(CP_UTF8, 0, wbuf.data(), wlen, &out[0], ulen, NULL, NULL);
        return out;
    }
    std::vector<wchar_t> wbuf(wlen);
    MultiByteToWideChar(936, 0, in, (int)n, wbuf.data(), wlen);
    int ulen = WideCharToMultiByte(CP_UTF8, 0, wbuf.data(), wlen, NULL, 0, NULL, NULL);
    std::string out(ulen, '\0');
    WideCharToMultiByte(CP_UTF8, 0, wbuf.data(), wlen, &out[0], ulen, NULL, NULL);
    return out;
#else
    return std::string(in, n);
#endif
}

std::string sh_json_escape(const std::string &raw_in) {
    std::string in = sh_ensure_utf8(raw_in.c_str());
    std::string out;
    out.reserve(in.size() + 16);
    out.push_back('"');
    for (size_t i = 0; i < in.size(); i++) {
        unsigned char c = (unsigned char)in[i];
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            case '\b': out += "\\b"; break;
            case '\f': out += "\\f"; break;
            default:
                if (c < 0x20) {
                    char buf[8];
                    snprintf(buf, sizeof(buf), "\\u%04x", (unsigned)c);
                    out += buf;
                } else {
                    out.push_back((char)c);
                }
        }
    }
    out.push_back('"');
    return out;
}

bool sh_resolve_url_to_relpaths(ShSession *s, const std::string &target, std::string &out_session_rel, std::string &out_repo_rel, apr_pool_t *pool) {
    const char *repos_root = NULL;
    if (svn_ra_get_repos_root2(s->ra, &repos_root, pool) != SVN_NO_ERROR || !repos_root) return false;
    std::string t = target;
    if (t.find("://") != std::string::npos) {
        const char *ct = svn_uri_canonicalize(t.c_str(), pool);
        if (ct && svn_uri_is_canonical(ct, pool)) t = ct;
    }
    while (!t.empty() && t.back() == '/') t.pop_back();
    std::string rr = repos_root;
    while (!rr.empty() && rr.back() == '/') rr.pop_back();

    std::string full_url;
    if (t.find("://") != std::string::npos) {
        full_url = t;
    } else if (!t.empty() && t[0] == '/') {
        full_url = rr + t;
    } else if (t.empty() || t == ".") {
        const char *su = NULL;
        if (svn_ra_get_session_url(s->ra, &su, pool) != SVN_NO_ERROR || !su) return false;
        full_url = su;
    } else {
        const char *su = NULL;
        if (svn_ra_get_session_url(s->ra, &su, pool) != SVN_NO_ERROR || !su) return false;
        std::string sus = su;
        while (!sus.empty() && sus.back() == '/') sus.pop_back();
        full_url = sus + "/" + t;
    }

    const char *su = NULL;
    if (svn_ra_get_session_url(s->ra, &su, pool) != SVN_NO_ERROR || !su) return false;
    std::string session_root_url = su;
    while (!session_root_url.empty() && session_root_url.back() == '/') session_root_url.pop_back();

    if (full_url == session_root_url) {
        out_session_rel = "";
        const char *rel_to_root0 = svn_uri_skip_ancestor(rr.c_str(), full_url.c_str(), pool);
        out_repo_rel = rel_to_root0 ? rel_to_root0 : "";
        return true;
    }
    const char *rel_to_sess = svn_uri_skip_ancestor(session_root_url.c_str(), full_url.c_str(), pool);
    if (rel_to_sess) {
        out_session_rel = rel_to_sess;
        while (!out_session_rel.empty() && out_session_rel.front() == '/') out_session_rel.erase(out_session_rel.begin());
        const char *rel_to_root1 = svn_uri_skip_ancestor(rr.c_str(), full_url.c_str(), pool);
        if (rel_to_root1) out_repo_rel = rel_to_root1;
        else out_repo_rel = out_session_rel;
        return true;
    }
    // Not under session root: allow repo-relative addressing if repos_root prefix matches
    const char *rel_to_root = svn_uri_skip_ancestor(rr.c_str(), full_url.c_str(), pool);
    if (rel_to_root) {
        out_repo_rel = rel_to_root;
        while (!out_repo_rel.empty() && out_repo_rel.front() == '/') out_repo_rel.erase(out_repo_rel.begin());
        out_session_rel = out_repo_rel;
        return true;
    }
    return false;
}

namespace {

struct LogCollector {
    std::string json = "[";
    bool first = true;
    size_t count = 0;
    bool message_only = false;
};

svn_error_t *log_receiver(void *baton, svn_log_entry_t *entry, apr_pool_t *pool) {
    LogCollector *lc = (LogCollector *)baton;
    if (entry->revision == SVN_INVALID_REVNUM) return SVN_NO_ERROR;
    if (lc->json.size() > 100 * 1024 * 1024) {
        return svn_error_create(SVN_ERR_CANCELLED, NULL, "log result too large");
    }
    if (!lc->first) lc->json += ",";
    lc->first = false;
    lc->count++;
    if (lc->message_only) {
        const char *msg = sh_hash_str(entry->revprops, SVN_PROP_REVISION_LOG);
        const char *dt = sh_hash_str(entry->revprops, SVN_PROP_REVISION_DATE);
        lc->json += "{\"rev\":" + std::to_string((long long)entry->revision);
        lc->json += ",\"message\":" + sh_json_escape(msg ? msg : "");
        lc->json += ",\"date\":" + sh_json_escape(dt ? dt : "");
        lc->json += "}";
        return SVN_NO_ERROR;
    }
    lc->json += "{\"rev\":" + std::to_string((long long)entry->revision);
    const char *author = sh_hash_str(entry->revprops, SVN_PROP_REVISION_AUTHOR);
    const char *date = sh_hash_str(entry->revprops, SVN_PROP_REVISION_DATE);
    const char *msg = sh_hash_str(entry->revprops, SVN_PROP_REVISION_LOG);
    lc->json += ",\"author\":" + sh_json_escape(author ? author : "");
    lc->json += ",\"date\":" + sh_json_escape(date ? date : "");
    lc->json += ",\"message\":" + sh_json_escape(msg ? msg : "");
    apr_hash_t *cp = entry->changed_paths2 ? entry->changed_paths2 : entry->changed_paths;
    if (cp) {
        lc->json += ",\"paths\":[";
        bool pf = true;
        apr_hash_index_t *hi;
        for (hi = apr_hash_first(pool, cp); hi; hi = apr_hash_next(hi)) {
            const void *k = NULL; void *v = NULL;
            apr_hash_this(hi, &k, NULL, &v);
            char action = '?';
            const char *cf_path = NULL;
            long long cf_rev = -1;
            int kind = 0;
            if (entry->changed_paths2) {
                svn_log_changed_path2_t *p2 = (svn_log_changed_path2_t *)v;
                action = p2->action;
                cf_path = p2->copyfrom_path;
                cf_rev = (long long)p2->copyfrom_rev;
                kind = (int)p2->node_kind;
            } else {
                svn_log_changed_path_t *p1 = (svn_log_changed_path_t *)v;
                action = p1->action;
                cf_path = p1->copyfrom_path;
                cf_rev = (long long)p1->copyfrom_rev;
            }
            if (!pf) lc->json += ",";
            pf = false;
            lc->json += "{\"path\":" + sh_json_escape(k ? (const char *)k : "");
            lc->json += ",\"action\":\"" + std::string(1, action) + "\"";
            lc->json += ",\"kind\":" + std::to_string(kind);
            if (cf_path) {
                lc->json += ",\"copyfrom_path\":" + sh_json_escape(cf_path);
                lc->json += ",\"copyfrom_rev\":" + std::to_string(cf_rev);
            }
            lc->json += "}";
        }
        lc->json += "]";
    } else {
        lc->json += ",\"paths\":[]";
    }
    lc->json += "}";
    return SVN_NO_ERROR;
}

void append_props_json(apr_hash_t *props, apr_pool_t *pool, std::string &json, bool &first, bool skip_wc_internal) {
    if (!props) return;
    apr_hash_index_t *hi;
    for (hi = apr_hash_first(pool, props); hi; hi = apr_hash_next(hi)) {
        const void *k = NULL; void *v = NULL;
        apr_hash_this(hi, &k, NULL, &v);
        const char *key = k ? (const char *)k : "";
        if (skip_wc_internal && (strncmp(key, "svn:entry:", 10) == 0 || strncmp(key, "svn:wc:", 7) == 0)) continue;
        svn_string_t *sv = (svn_string_t *)v;
        if (!first) json += ",";
        first = false;
        json += sh_json_escape(key) + ":";
        if (sv && sv->data) json += sh_json_escape(std::string(sv->data, sv->len));
        else json += "null";
    }
}

svn_error_t *proplist_receiver(void *baton, const char *path, apr_hash_t *prop_hash, apr_array_header_t *inherited_props, apr_pool_t *pool) {
    std::string *pj = (std::string *)baton;
    bool first = (pj->size() <= 1);
    append_props_json(prop_hash, pool, *pj, first, true);
    return SVN_NO_ERROR;
}

const char *wc_status_name(int k) {
    switch (k) {
        case 1: return "none";
        case 2: return "unversioned";
        case 3: return "normal";
        case 4: return "added";
        case 5: return "missing";
        case 6: return "deleted";
        case 7: return "replaced";
        case 8: return "modified";
        case 9: return "merged";
        case 10: return "conflicted";
        case 11: return "obstructed";
        case 12: return "ignored";
        case 13: return "external";
        case 14: return "incomplete";
        default: return "other";
    }
}

svn_error_t *status_receiver(void *baton, const char *path, const svn_client_status_t *st, apr_pool_t *pool) {
    std::string *js = (std::string *)baton;
    if (js->size() > 1) js->push_back(',');
    *js += "{\"path\":" + sh_json_escape(path ? path : "");
    *js += ",\"node\":\"" + std::string(wc_status_name(st->node_status)) + "\"";
    *js += ",\"text\":\"" + std::string(wc_status_name(st->text_status)) + "\"";
    *js += ",\"prop\":\"" + std::string(wc_status_name(st->prop_status)) + "\"";
    *js += ",\"conflicted\":" + std::string(st->conflicted ? "true" : "false");
    *js += ",\"versioned\":" + std::string(st->versioned ? "true" : "false");
    *js += ",\"revision\":" + std::to_string((long long)st->revision);
    *js += ",\"changed_rev\":" + std::to_string((long long)st->changed_rev);
    *js += ",\"kind\":" + std::to_string((int)st->kind);
    *js += "}";
    return SVN_NO_ERROR;
}

svn_error_t *blame_receiver4(void *baton, apr_int64_t line_no, svn_revnum_t revision, apr_hash_t *rev_props,
                             svn_revnum_t merged_revision, apr_hash_t *merged_rev_props, const char *merged_path,
                             const svn_string_t *line, svn_boolean_t local_change, apr_pool_t *pool) {
    std::string *js = (std::string *)baton;
    if (js->size() > 30 * 1024 * 1024) return SVN_NO_ERROR;
    if (js->size() > 1) js->push_back(',');
    const char *author = sh_hash_str(rev_props, SVN_PROP_REVISION_AUTHOR);
    const char *date = sh_hash_str(rev_props, SVN_PROP_REVISION_DATE);
    *js += "{\"rev\":" + std::to_string((long long)revision) + ",\"line_no\":" + std::to_string((long long)line_no);
    *js += ",\"author\":" + sh_json_escape(author ? author : "");
    *js += ",\"date\":" + sh_json_escape(date ? date : "");
    *js += ",\"text\":";
    if (line && line->data) *js += sh_json_escape(std::string(line->data, line->len));
    else *js += "\"\"";
    *js += "}";
    return SVN_NO_ERROR;
}

svn_error_t *commit_info_cb(const svn_commit_info_t *ci, void *baton, apr_pool_t *pool) {
    struct Info { long long rev; std::string author, date; } *inf = (struct Info *)baton;
    if (ci) {
        inf->rev = (long long)ci->revision;
        inf->author = ci->author ? ci->author : "";
        inf->date = ci->date ? ci->date : "";
    }
    return SVN_NO_ERROR;
}

svn_error_t *wc_log_msg_func3(const char **log_msg, const char **tmp_file, const apr_array_header_t *commit_items, void *baton, apr_pool_t *pool) {
    (void)tmp_file; (void)commit_items;
    const char *msg = (const char *)baton;
    *log_msg = msg ? apr_pstrdup(pool, msg) : "";
    return SVN_NO_ERROR;
}

} // namespace

extern "C" {

SHIM_EXPORT void shim_init(void) {
    std::call_once(sh_init_flag(), []() {
        apr_initialize();
        setlocale(LC_ALL, "");
    });
}

SHIM_EXPORT void *shim_context_create(const char *config_dir, const char *username, const char *password,
                                      int non_interactive, int trust_all_certs, char **err_out) {
    std::lock_guard<std::mutex> open_lk(global_open_mutex());
    shim_init();
    ShContext *ctx = new ShContext();
    if (config_dir) ctx->config_dir = config_dir;
    if (username) ctx->username = username;
    if (password) ctx->password = password;
    ctx->non_interactive = non_interactive != 0;
    ctx->trust_all_certs = trust_all_certs != 0;
    if (const char *nc = getenv("SVNAGENT_SVN_NO_AUTH_CACHE")) {
        if (nc[0] == '1' || strcmp(nc, "true") == 0) ctx->no_auth_cache = true;
    }
    if (!ctx->username.empty() && !ctx->password.empty()) {
        // Never persist explicit password credentials passed via environment/flags into ~/.subversion or Keychain.
        ctx->no_auth_cache = true;
    }
    apr_pool_create(&ctx->pool, NULL);

    svn_error_t *e = svn_config_get_config(&ctx->cfg, ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(), ctx->pool);
    if (e) { if (err_out) *err_out = sh_format_err(e); apr_pool_destroy(ctx->pool); delete ctx; return NULL; }

    e = svn_client_create_context2(&ctx->client_ctx, ctx->cfg, ctx->pool);
    if (e) { if (err_out) *err_out = sh_format_err(e); apr_pool_destroy(ctx->pool); delete ctx; return NULL; }

    svn_auth_baton_t *ab = NULL;
    svn_config_t *cfg_c = (svn_config_t *)apr_hash_get(ctx->cfg, SVN_CONFIG_CATEGORY_CONFIG, APR_HASH_KEY_STRING);
    e = svn_cmdline_create_auth_baton2(&ab, ctx->non_interactive ? TRUE : FALSE,
                                      ctx->username.empty() ? NULL : ctx->username.c_str(),
                                      ctx->password.empty() ? NULL : ctx->password.c_str(),
                                      ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(),
                                      ctx->no_auth_cache ? TRUE : FALSE,
                                      ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                      ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                      ctx->trust_all_certs ? TRUE : FALSE, cfg_c, NULL, NULL, ctx->pool);
    if (e) { if (err_out) *err_out = sh_format_err(e); apr_pool_destroy(ctx->pool); delete ctx; return NULL; }
    ctx->client_ctx->auth_baton = ab;
    return (void *)ctx;
}

SHIM_EXPORT void shim_context_free(void *ctx_h) {
    if (!ctx_h) return;
    ShContext *ctx = (ShContext *)ctx_h;
    apr_pool_destroy(ctx->pool);
    delete ctx;
}

SHIM_EXPORT void *shim_session_open(void *ctx_h, const char *url, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    // Serializing handshake/auth protects:
    //  - macOS Keychain SecKeychain* dispatch_once init on first credential lookup;
    //  - Cyrus SASL plugin global init (crammd5, etc.);
    //  - shared ~/.subversion/auth cache files.
    // Established sessions perform network I/O on their own pools/connections without this lock.
    std::lock_guard<std::mutex> open_lk(global_open_mutex());
    ShSession *s = new ShSession();
    // Independent root pool (parent = NULL): never linked into ctx->pool's child list,
    // so apr_pool_create / apr_pool_destroy on sibling sessions from different threads never race.
    apr_pool_create(&s->pool, NULL);
    s->config_dir = ctx->config_dir;
    s->username = ctx->username;
    s->password = ctx->password;
    s->non_interactive = ctx->non_interactive;
    s->trust_all_certs = ctx->trust_all_certs;
    s->no_auth_cache = ctx->no_auth_cache;
    s->scratch = svn_pool_create(s->pool);
    const char *in_url = url ? url : "";
    const char *canon_url = in_url;
    if (strstr(in_url, "://") != NULL) {
        const char *cu = svn_uri_canonicalize(in_url, s->pool);
        if (cu && svn_uri_is_canonical(cu, s->pool)) {
            canon_url = cu;
        }
    }
    s->url = canon_url;

    // Per-session cfg hash copy and per-session auth_baton:
    // libsvn auth_baton and svn_ra_reparent must never be shared across concurrent sessions.
    s->cfg = NULL;
    svn_error_t *e = svn_config_get_config(&s->cfg, ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(), s->pool);
    svn_auth_baton_t *ab = NULL;
    if (!e) {
        svn_config_t *cfg_c = (svn_config_t *)apr_hash_get(s->cfg, SVN_CONFIG_CATEGORY_CONFIG, APR_HASH_KEY_STRING);
        e = svn_cmdline_create_auth_baton2(&ab, ctx->non_interactive ? TRUE : FALSE,
                                          ctx->username.empty() ? NULL : ctx->username.c_str(),
                                          ctx->password.empty() ? NULL : ctx->password.c_str(),
                                          ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(),
                                          s->no_auth_cache ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, cfg_c, NULL, NULL, s->pool);
    }
    svn_ra_callbacks2_t *cbs = NULL;
    if (!e) {
        e = svn_ra_create_callbacks(&cbs, s->pool);
    }
    if (!e) {
        cbs->auth_baton = ab;
        e = svn_ra_open5(&s->ra, NULL, NULL, canon_url, NULL, cbs, NULL, s->cfg, s->pool);
    }
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(s->pool);
        delete s;
        return NULL;
    }
    return (void *)s;
}

SHIM_EXPORT void shim_session_free(void *sess_h) {
    if (!sess_h) return;
    ShSession *s = (ShSession *)sess_h;
    apr_pool_destroy(s->pool);
    delete s;
}

SHIM_EXPORT int shim_session_reparent(void *sess_h, const char *url, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::lock_guard<std::mutex> open_lk(global_open_mutex());
    const char *canon_url = url ? url : "";
    if (strstr(canon_url, "://") != NULL) {
        const char *cu = svn_uri_canonicalize(canon_url, s->scratch);
        if (cu && svn_uri_is_canonical(cu, s->scratch)) {
            canon_url = cu;
        } else {
            char *em = sh_dup_cstr("URL is not canonical for reparent");
            if (err_out) *err_out = em;
            apr_pool_clear(s->scratch);
            return 0;
        }
    }
    svn_error_t *e = svn_ra_reparent(s->ra, canon_url, s->scratch);
    apr_pool_clear(s->scratch);
    if (e) { if (err_out) *err_out = sh_format_err(e); return 0; }
    s->url = canon_url;
    return 1;
}

SHIM_EXPORT char *shim_session_get_url(void *sess_h, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    const char *u = NULL;
    svn_error_t *e = svn_ra_get_session_url(s->ra, &u, s->scratch);
    char *out = (!e && u) ? sh_dup_cstr(u) : NULL;
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_clear(s->scratch);
    return out;
}

SHIM_EXPORT int64_t shim_get_latest_rev(void *sess_h, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    svn_revnum_t rev = 0;
    svn_error_t *e = svn_ra_get_latest_revnum(s->ra, &rev, s->scratch);
    apr_pool_clear(s->scratch);
    if (e) { if (err_out) *err_out = sh_format_err(e); return -1; }
    return (int64_t)rev;
}

SHIM_EXPORT char *shim_get_repos_root(void *sess_h, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    const char *root = NULL;
    svn_error_t *e = svn_ra_get_repos_root2(s->ra, &root, s->scratch);
    char *out = (!e && root) ? sh_dup_cstr(root) : NULL;
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_clear(s->scratch);
    return out;
}

// Path can be relative to session or full URL (auto-translated). Returns JSON object of dirents.
SHIM_EXPORT char *shim_get_dir(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL; open session at repository root to cross branches");
        return NULL;
    }
    apr_hash_t *dirents = NULL;
    svn_revnum_t fetched = 0;
    uint32_t fields = SVN_DIRENT_KIND | SVN_DIRENT_SIZE | SVN_DIRENT_CREATED_REV | SVN_DIRENT_LAST_AUTHOR | SVN_DIRENT_TIME;
    svn_error_t *e = svn_ra_get_dir2(s->ra, &dirents, &fetched, NULL, srel.c_str(), (svn_revnum_t)rev, fields, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    std::string json = "{\"fetched_rev\":" + std::to_string((long long)fetched) + ",\"entries\":{";
    bool first = true;
    apr_hash_index_t *hi;
    for (hi = apr_hash_first(s->scratch, dirents); hi; hi = apr_hash_next(hi)) {
        const void *k = NULL; void *v = NULL;
        apr_hash_this(hi, &k, NULL, &v);
        svn_dirent_t *d = (svn_dirent_t *)v;
        if (!first) json += ",";
        first = false;
        json += sh_json_escape(k ? (const char *)k : "") + ":{";
        json += "\"kind\":" + std::to_string((int)d->kind);
        json += ",\"size\":" + std::to_string((long long)d->size);
        json += ",\"changed_rev\":" + std::to_string((long long)d->created_rev);
        json += ",\"author\":" + sh_json_escape(d->last_author ? d->last_author : "");
        json += "}";
    }
    json += "}}";
    char *out = sh_dup_cstr(json.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

// Compact dirent JSON array for high-throughput tree indexing:
// {"rev":<fetched_rev>,"entries":[["name",kind,size,created_rev], ...]}
// Only requests KIND | SIZE | CREATED_REV (skips author/time strings on the wire and in JSON).
SHIM_EXPORT char *shim_get_dir_fast(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    apr_hash_t *dirents = NULL;
    svn_revnum_t fetched = 0;
    uint32_t fields = SVN_DIRENT_KIND | SVN_DIRENT_SIZE | SVN_DIRENT_CREATED_REV;
    svn_error_t *e = svn_ra_get_dir2(s->ra, &dirents, &fetched, NULL, srel.c_str(), (svn_revnum_t)rev, fields, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    std::string json = "{\"rev\":";
    json += std::to_string((long long)fetched);
    json += ",\"entries\":[";
    bool first = true;
    apr_hash_index_t *hi;
    for (hi = apr_hash_first(s->scratch, dirents); hi; hi = apr_hash_next(hi)) {
        const void *k = NULL; void *v = NULL;
        apr_hash_this(hi, &k, NULL, &v);
        svn_dirent_t *d = (svn_dirent_t *)v;
        if (!first) json += ",";
        first = false;
        json += "[";
        json += sh_json_escape(k ? (const char *)k : "");
        json += "," + std::to_string((int)d->kind);
        json += "," + std::to_string((long long)d->size);
        json += "," + std::to_string((long long)d->created_rev);
        json += "]";
    }
    json += "]}";
    char *out = sh_dup_cstr(json.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

// Raw file fetch without computing MD5 or building props JSON. Returns malloc'd buffer (*out_len bytes).
SHIM_EXPORT char *shim_get_file_raw(void *sess_h, const char *path, int64_t rev, size_t *out_len, int64_t *committed_rev_out, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    if (committed_rev_out) *committed_rev_out = 0;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    svn_stringbuf_t *sb = svn_stringbuf_create_empty(s->scratch);
    svn_stream_t *st = svn_stream_from_stringbuf(sb, s->scratch);
    svn_revnum_t frev = 0;
    apr_hash_t *props = NULL;
    svn_error_t *e = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, st, &frev, &props, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    if (committed_rev_out) {
        const char *cr = sh_hash_str(props, "svn:entry:committed-rev");
        *committed_rev_out = cr ? (int64_t)atoll(cr) : (int64_t)frev;
    }
    char *buf = sh_dup_buf(sb->data, sb->len, out_len);
    apr_pool_clear(s->scratch);
    return buf;
}

// ---------------- Zero-checkout streaming tree grep via svn_ra_do_update3 + custom memory editor ----------------
// Protocol: session anchored at target directory URL; single clean report:
//   set_path("", head_rev, svn_depth_infinity, start_empty=TRUE) -> server streams fulltext of all files
//   in that subtree in one connection (compressed svndiff windows), ZERO local WC needed.

typedef int (*ShStreamFileCb)(const char *relpath, const char *data, size_t len, int64_t committed_rev, void *cb_baton);

struct ShGrepEditBaton {
    int64_t target_rev = 0;
    bool stop_requested = false;
    bool cb_enabled = true;
    ShStreamFileCb cb = NULL;
    void *cb_baton = NULL;
    int files_streamed = 0;
    int files_decoded = 0;
    int64_t max_decode_size = 0;
};

struct ShGrepDirBaton {
    ShGrepEditBaton *eb = NULL;
    std::string relpath;
};

struct ShGrepFileBaton {
    ShGrepEditBaton *eb = NULL;
    std::string relpath;
    int64_t crev = 0;
    int64_t file_size = -1;
    bool skip = false;
    apr_pool_t *pool = NULL;
    svn_stringbuf_t *sb = NULL;
};

static svn_error_t *sg_set_target_rev(void *edit_baton, svn_revnum_t target_rev, apr_pool_t *scratch_pool) {
    ShGrepEditBaton *eb = (ShGrepEditBaton *)edit_baton;
    eb->target_rev = (int64_t)target_rev;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_open_root(void *edit_baton, svn_revnum_t base_revision, apr_pool_t *result_pool, void **root_baton) {
    ShGrepEditBaton *eb = (ShGrepEditBaton *)edit_baton;
    ShGrepDirBaton *db = new ShGrepDirBaton();
    db->eb = eb;
    db->relpath = "";
    *root_baton = db;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_add_directory(const char *path, void *parent_baton, const char *copyfrom_path, svn_revnum_t copyfrom_revision, apr_pool_t *result_pool, void **child_baton) {
    ShGrepDirBaton *pdb = (ShGrepDirBaton *)parent_baton;
    ShGrepDirBaton *db = new ShGrepDirBaton();
    db->eb = pdb->eb;
    db->relpath = path ? path : "";
    *child_baton = db;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_open_directory(const char *path, void *parent_baton, svn_revnum_t base_revision, apr_pool_t *result_pool, void **child_baton) {
    ShGrepDirBaton *pdb = (ShGrepDirBaton *)parent_baton;
    ShGrepDirBaton *db = new ShGrepDirBaton();
    db->eb = pdb->eb;
    db->relpath = path ? path : "";
    *child_baton = db;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_close_directory(void *dir_baton, apr_pool_t *scratch_pool) {
    ShGrepDirBaton *db = (ShGrepDirBaton *)dir_baton;
    delete db;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_delete_entry(const char *path, svn_revnum_t revision, void *parent_baton, apr_pool_t *scratch_pool) {
    return SVN_NO_ERROR;
}

static svn_error_t *sg_absent_directory(const char *path, void *parent_baton, apr_pool_t *scratch_pool) {
    return SVN_NO_ERROR;
}

static svn_error_t *sg_absent_file(const char *path, void *parent_baton, apr_pool_t *scratch_pool) {
    return SVN_NO_ERROR;
}

static bool sg_is_binary_name(const std::string &p) {
    size_t dot = p.rfind('.');
    if (dot == std::string::npos) return false;
    std::string ext = p.substr(dot);
    for (size_t i = 0; i < ext.size(); i++) ext[i] = (char)tolower((unsigned char)ext[i]);
    static const char *bin_exts[] = {
        ".exe", ".dll", ".pdb", ".lib", ".exp", ".ilk", ".obj", ".o", ".a", ".so", ".dylib", ".pyc", ".pyd", ".pyo",
        ".class", ".jar", ".apk", ".ipa", ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tga", ".dds", ".ico", ".webp",
        ".psd", ".tif", ".tiff", ".zip", ".7z", ".rar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tar",
        ".mp3", ".wav", ".ogg", ".wma", ".mp4", ".mov", ".avi", ".mkv", ".flv", ".webm", ".pdf", ".fbx",
        ".pak", ".bundle", ".asset", ".skeleton", ".mesh", ".model", ".material", ".hmat", ".anim", ".uasset",
        ".xlsx", ".xls", ".docx", ".doc", ".pptx", ".ttf", ".otf", ".woff", ".woff2", ".dat", NULL
    };
    for (int i = 0; bin_exts[i]; i++) {
        if (ext == bin_exts[i]) return true;
    }
    return false;
}

static svn_error_t *sg_file_open_common(const char *path, ShGrepDirBaton *pdb, void **file_baton) {
    apr_pool_t *fp = svn_pool_create(NULL);
    ShGrepFileBaton *fb = new ShGrepFileBaton();
    fb->eb = pdb->eb;
    fb->relpath = path ? path : "";
    fb->pool = fp;
    fb->sb = NULL;
    fb->skip = sg_is_binary_name(fb->relpath);
    *file_baton = fb;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_add_file(const char *path, void *parent_baton, const char *copyfrom_path, svn_revnum_t copyfrom_revision, apr_pool_t *result_pool, void **file_baton) {
    return sg_file_open_common(path, (ShGrepDirBaton *)parent_baton, file_baton);
}

static svn_error_t *sg_open_file(const char *path, void *parent_baton, svn_revnum_t base_revision, apr_pool_t *result_pool, void **file_baton) {
    return sg_file_open_common(path, (ShGrepDirBaton *)parent_baton, file_baton);
}

static svn_error_t *sg_apply_textdelta(void *file_baton, const char *base_checksum, apr_pool_t *result_pool, svn_txdelta_window_handler_t *handler, void **handler_baton) {
    ShGrepFileBaton *fb = (ShGrepFileBaton *)file_baton;
    ShGrepEditBaton *eb = fb->eb;
    if (fb->skip || eb->stop_requested || !eb->cb_enabled || (eb->max_decode_size > 0 && fb->file_size > eb->max_decode_size)) {
        *handler = svn_delta_noop_window_handler;
        *handler_baton = NULL;
        return SVN_NO_ERROR;
    }
    fb->sb = svn_stringbuf_create_empty(fb->pool);
    svn_stream_t *tstream = svn_stream_from_stringbuf(fb->sb, fb->pool);
    svn_stringbuf_t *empty_src = svn_stringbuf_create_empty(fb->pool);
    svn_stream_t *sstream = svn_stream_from_stringbuf(empty_src, fb->pool);
    svn_txdelta_apply(sstream, tstream, NULL, fb->relpath.c_str(), fb->pool, handler, handler_baton);
    return SVN_NO_ERROR;
}

static svn_error_t *sg_change_file_prop(void *file_baton, const char *name, const svn_string_t *value, apr_pool_t *scratch_pool) {
    ShGrepFileBaton *fb = (ShGrepFileBaton *)file_baton;
    if (name && value && value->data) {
        if (strcmp(name, "svn:entry:committed-rev") == 0) {
            fb->crev = atoll(value->data);
        } else if (strcmp(name, "svn:entry:wc:file-size") == 0) {
            fb->file_size = atoll(value->data);
        } else if (strcmp(name, SVN_PROP_MIME_TYPE) == 0) {
            if (strstr(value->data, "octet-stream") != NULL) fb->skip = true;
        }
    }
    return SVN_NO_ERROR;
}

static svn_error_t *sg_close_file(void *file_baton, const char *text_checksum, apr_pool_t *scratch_pool) {
    ShGrepFileBaton *fb = (ShGrepFileBaton *)file_baton;
    ShGrepEditBaton *eb = fb->eb;
    eb->files_streamed++;
    if (fb->sb && !fb->skip) {
        eb->files_decoded++;
        if (!eb->stop_requested && eb->cb_enabled && eb->cb) {
            const char *data = fb->sb->data ? fb->sb->data : "";
            int stop = eb->cb(fb->relpath.c_str(), data, fb->sb->len, fb->crev, eb->cb_baton);
            if (stop) {
                eb->stop_requested = true;
                eb->cb_enabled = false;
            }
        }
    }
    apr_pool_destroy(fb->pool);
    delete fb;
    return SVN_NO_ERROR;
}

static svn_error_t *sg_close_edit(void *edit_baton, apr_pool_t *scratch_pool) {
    return SVN_NO_ERROR;
}

static svn_error_t *sg_abort_edit(void *edit_baton, apr_pool_t *scratch_pool) {
    return SVN_NO_ERROR;
}

SHIM_EXPORT char *shim_ra_stream_files(
    void *sess_h,
    int64_t target_rev,
    const char *exclude_dirs_csv,
    int64_t max_decode_size,
    ShStreamFileCb cb,
    void *cb_baton,
    char **err_out
) {
    ShSession *s = (ShSession *)sess_h;
    apr_pool_t *pool = svn_pool_create(NULL);
    apr_pool_t *scratch = svn_pool_create(pool);

    svn_revnum_t rev_to = target_rev;
    if (rev_to < 0) {
        svn_error_t *le = svn_ra_get_latest_revnum(s->ra, &rev_to, scratch);
        if (le) { if (err_out) *err_out = sh_format_err(le); svn_error_clear(le); apr_pool_destroy(pool); return NULL; }
    }

    svn_delta_editor_t *ed = svn_delta_default_editor(pool);
    ed->set_target_revision = sg_set_target_rev;
    ed->open_root = sg_open_root;
    ed->add_directory = sg_add_directory;
    ed->open_directory = sg_open_directory;
    ed->close_directory = sg_close_directory;
    ed->delete_entry = sg_delete_entry;
    ed->absent_directory = sg_absent_directory;
    ed->add_file = sg_add_file;
    ed->open_file = sg_open_file;
    ed->apply_textdelta = sg_apply_textdelta;
    ed->change_file_prop = sg_change_file_prop;
    ed->close_file = sg_close_file;
    ed->absent_file = sg_absent_file;
    ed->close_edit = sg_close_edit;
    ed->abort_edit = sg_abort_edit;

    ShGrepEditBaton eb;
    eb.cb = cb;
    eb.cb_baton = cb_baton;
    eb.target_rev = (int64_t)rev_to;
    eb.max_decode_size = max_decode_size;

    const svn_ra_reporter3_t *reporter = NULL;
    void *report_baton = NULL;

    svn_error_t *err = svn_ra_do_update3(
        s->ra, &reporter, &report_baton, rev_to, "", svn_depth_infinity,
        FALSE /* send_copyfrom_args */, FALSE /* ignore_ancestry */,
        ed, &eb, pool, scratch
    );

    if (!err) {
        // Single clean report on session root at exact rev_to: server streams fulltext of all files
        // in this subtree. Client-side callback filters exact candidate paths.
        err = reporter->set_path(report_baton, "", rev_to, svn_depth_infinity, TRUE, NULL, scratch);
        if (!err) {
            err = reporter->finish_report(report_baton, scratch);
        }
    }

    bool stopped_early = eb.stop_requested;
    int files_streamed = eb.files_streamed;
    int files_decoded = eb.files_decoded;
    if (err && stopped_early) {
        svn_error_clear(err);
        err = NULL;
    }

    char *out = NULL;
    if (err) {
        if (err_out) *err_out = sh_format_err(err);
        svn_error_clear(err);
    } else {
        std::string j = "{\"files_streamed\":";
        j += std::to_string(files_streamed);
        j += ",\"files_decoded\":";
        j += std::to_string(files_decoded);
        j += ",\"stopped_early\":";
        j += stopped_early ? "true" : "false";
        j += ",\"rev\":";
        j += std::to_string((long long)rev_to);
        j += "}";
        out = sh_dup_cstr(j.c_str());
    }
    apr_pool_destroy(pool);
    return out;
}

SHIM_EXPORT char *shim_stat(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    svn_dirent_t *dent = NULL;
    svn_error_t *e = svn_ra_stat(s->ra, srel.c_str(), (svn_revnum_t)rev, &dent, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    std::string json = "{";
    if (dent) {
        json += "\"exists\":true,\"kind\":" + std::to_string((int)dent->kind);
        json += ",\"size\":" + std::to_string((long long)dent->size);
        json += ",\"created_rev\":" + std::to_string((long long)dent->created_rev);
        json += ",\"author\":" + sh_json_escape(dent->last_author ? dent->last_author : "");
    } else {
        json += "\"exists\":false";
    }
    json += "}";
    char *out = sh_dup_cstr(json.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

// Lightweight fingerprint: get_file with stream=NULL to fetch entry props (md5 checksum, committed-rev, size)
// and node kind via stat when get_file reports directory/not-found. Avoids buffering large binary payloads
// when only identity comparison is needed.
SHIM_EXPORT char *shim_file_fingerprint(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    apr_hash_t *props = NULL;
    svn_revnum_t frev = 0;
    svn_error_t *e = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, NULL, &frev, &props, s->scratch);
    if (e) {
        int apr_err = e->apr_err;
        svn_error_clear(e);
        if (apr_err == SVN_ERR_FS_NOT_FOUND || apr_err == SVN_ERR_RA_DAV_PATH_NOT_FOUND || apr_err == SVN_ERR_RA_NOT_IMPLEMENTED || apr_err == SVN_ERR_UNSUPPORTED_FEATURE) {
            if (apr_err == SVN_ERR_RA_NOT_IMPLEMENTED || apr_err == SVN_ERR_UNSUPPORTED_FEATURE) {
                // Fallback for file:// (local FS) which requires non-null stream to return props
                svn_stringbuf_t *sb = svn_stringbuf_create_empty(s->scratch);
                svn_error_t *e2 = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, svn_stream_from_stringbuf(sb, s->scratch), &frev, &props, s->scratch);
                if (e2) { *err_out = sh_format_err(e2); svn_error_clear(e2); apr_pool_clear(s->scratch); return NULL; }
            } else {
                // Check whether path is a directory or truly missing
                svn_dirent_t *dent = NULL;
                svn_error_t *es = svn_ra_stat(s->ra, srel.c_str(), (svn_revnum_t)rev, &dent, s->scratch);
                if (!es && dent && dent->kind == svn_node_dir) {
                    std::string j = "{\"exists\":true,\"is_dir\":true,\"size\":-1,\"created_rev\":" + std::to_string((long long)dent->created_rev) + "}";
                    char *out = sh_dup_cstr(j.c_str());
                    apr_pool_clear(s->scratch);
                    return out;
                }
                if (es) svn_error_clear(es);
                char *out = sh_dup_cstr("{\"exists\":false}");
                apr_pool_clear(s->scratch);
                return out;
            }
        } else {
            // Could be directory on server raising E160017 / E200009; check stat
            svn_dirent_t *dent = NULL;
            svn_error_t *es = svn_ra_stat(s->ra, srel.c_str(), (svn_revnum_t)rev, &dent, s->scratch);
            if (!es && dent) {
                if (dent->kind == svn_node_dir) {
                    std::string j = "{\"exists\":true,\"is_dir\":true,\"size\":-1,\"created_rev\":" + std::to_string((long long)dent->created_rev) + "}";
                    char *out = sh_dup_cstr(j.c_str());
                    apr_pool_clear(s->scratch);
                    return out;
                }
            }
            if (es) svn_error_clear(es);
            // Fallback with real stream
            svn_stringbuf_t *sb = svn_stringbuf_create_empty(s->scratch);
            svn_error_t *e2 = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, svn_stream_from_stringbuf(sb, s->scratch), &frev, &props, s->scratch);
            if (e2) {
                int ap2 = e2->apr_err;
                svn_error_clear(e2);
                if (ap2 == SVN_ERR_FS_NOT_FOUND || ap2 == SVN_ERR_RA_DAV_PATH_NOT_FOUND) {
                    char *out = sh_dup_cstr("{\"exists\":false}");
                    apr_pool_clear(s->scratch);
                    return out;
                }
                *err_out = sh_format_err(svn_error_create(ap2, NULL, "fingerprint failed"));
                apr_pool_clear(s->scratch);
                return NULL;
            }
        }
    }
    const char *md5 = sh_hash_str(props, "svn:entry:checksum");
    const char *crev_s = sh_hash_str(props, "svn:entry:committed-rev");
    long long crev = crev_s ? atoll(crev_s) : (long long)frev;
    std::string j = "{\"exists\":true,\"is_dir\":false,\"fetched_rev\":" + std::to_string((long long)frev) + ",\"created_rev\":" + std::to_string(crev);
    svn_dirent_t *dent_sz = NULL;
    if (svn_ra_stat(s->ra, srel.c_str(), (svn_revnum_t)rev, &dent_sz, s->scratch) == SVN_NO_ERROR && dent_sz) {
        j += ",\"size\":" + std::to_string((long long)dent_sz->size);
        j += ",\"stat_created_rev\":" + std::to_string((long long)dent_sz->created_rev);
    }
    const char *szs = sh_hash_str(props, "svn:entry:wc:file-size");
    if (!szs) szs = sh_hash_str(props, "svn:entry:size");
    if (szs) j += ",\"size\":" + std::string(szs);
    if (md5) {
        std::string md5_std = md5;
        for (size_t i = 0; i < md5_std.size(); i++) md5_std[i] = (char)tolower((unsigned char)md5_std[i]);
        j += ",\"md5\":" + sh_json_escape(md5_std);
    }
    const char *mime = sh_hash_str(props, "svn:mime-type");
    if (mime) j += ",\"mime_type\":" + sh_json_escape(mime);
    j += "}";
    char *out = sh_dup_cstr(j.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

SHIM_EXPORT char *shim_get_file(void *sess_h, const char *path, int64_t rev, size_t *out_len, char **meta_out, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    svn_stringbuf_t *sb = svn_stringbuf_create_empty(s->scratch);
    svn_stream_t *st = svn_stream_from_stringbuf(sb, s->scratch);
    svn_revnum_t frev = 0;
    apr_hash_t *props = NULL;
    svn_error_t *e = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, st, &frev, &props, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    char *buf = sh_dup_buf(sb->data, sb->len, out_len);
    if (meta_out) {
        std::string mj = "{\"fetched_rev\":" + std::to_string((long long)frev);
        const char *cr = sh_hash_str(props, "svn:entry:committed-rev");
        mj += ",\"committed_rev\":" + (cr ? std::string(cr) : std::to_string((long long)frev));
        const char *ck = sh_hash_str(props, "svn:entry:checksum");
        if (ck && strlen(ck) == 32) {
            std::string hexmd5 = ck;
            for (size_t i = 0; i < hexmd5.size(); i++) hexmd5[i] = (char)tolower((unsigned char)hexmd5[i]);
            mj += ",\"md5\":" + sh_json_escape(hexmd5);
        } else {
            unsigned char digest[APR_MD5_DIGESTSIZE];
            apr_md5(digest, sb->data, sb->len);
            char hexbuf[33];
            static const char *hex = "0123456789abcdef";
            for (int i = 0; i < 16; i++) { hexbuf[i*2] = hex[digest[i] >> 4]; hexbuf[i*2+1] = hex[digest[i] & 15]; }
            hexbuf[32] = 0;
            mj += ",\"md5\":\"" + std::string(hexbuf) + "\"";
        }
        mj += ",\"size\":" + std::to_string((long long)sb->len);
        mj += ",\"author\":" + sh_json_escape(sh_hash_str(props, "svn:entry:last-author") ? sh_hash_str(props, "svn:entry:last-author") : "");
        mj += ",\"props\":{";
        bool first = true;
        append_props_json(props, s->scratch, mj, first, true);
        mj += "}}";
        *meta_out = sh_dup_cstr(mj.c_str());
    }
    apr_pool_clear(s->scratch);
    return buf;
}

SHIM_EXPORT void shim_free(void *ptr) {
    free(ptr);
}

namespace {
svn_error_t *sh_mem_sink_write(void *baton, const char *data, apr_size_t *len) {
    std::string *out = (std::string *)baton;
    if (data && len && *len > 0) out->append(data, *len);
    return SVN_NO_ERROR;
}
}

SHIM_EXPORT char *shim_normalize_eol_to_repo_form(const char *data, size_t len, const char *eol_style_value, int repair, size_t *out_len, char **err_out) {
    if (!eol_style_value || !eol_style_value[0]) {
        if (err_out) *err_out = sh_dup_cstr("empty svn:eol-style value passed to normalizer");
        return NULL;
    }
    apr_pool_t *tp = NULL;
    apr_pool_create(&tp, NULL);
    svn_subst_eol_style_t style = svn_subst_eol_style_none;
    const char *eol_str = NULL;
    svn_subst_eol_style_from_value(&style, &eol_str, eol_style_value);

    svn_stringbuf_t *in_sb = svn_stringbuf_ncreate(data ? data : "", len, tp);
    svn_stream_t *src = svn_stream_from_stringbuf(in_sb, tp);
    svn_stream_t *tr = NULL;
    svn_error_t *e = svn_subst_stream_translated_to_normal_form(&tr, src, style, eol_str, repair ? TRUE : FALSE, NULL, tp);
    std::string out;
    if (!e) {
        svn_stream_t *sink = svn_stream_create(&out, tp);
        svn_stream_set_write(sink, sh_mem_sink_write);
        e = svn_stream_copy3(tr, sink, NULL, NULL, tp);
    }
    char *result = NULL;
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
    } else {
        result = sh_dup_buf(out.data(), out.size(), out_len);
    }
    apr_pool_destroy(tp);
    return result;
}

SHIM_EXPORT char *shim_log(void *sess_h, const char *path, int64_t start_rev, int64_t end_rev, int limit, int discover_paths, int message_only, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    LogCollector lc;
    lc.message_only = (message_only != 0);
    std::string srel, rrel;
    if (path && path[0]) {
        if (!sh_resolve_url_to_relpaths(s, path, srel, rrel, s->scratch)) {
            apr_pool_clear(s->scratch);
            if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
            return NULL;
        }
    }
    // Always pass non-NULL paths with session-relative relpath ("" for session root).
    // Passing NULL to svn_ra_get_log2 means repository ROOT, which hits authz-unreadable sibling branches on /svn!
    apr_array_header_t *paths = apr_array_make(s->scratch, 1, sizeof(const char *));
    APR_ARRAY_PUSH(paths, const char *) = apr_pstrdup(s->scratch, srel.c_str());
    const char *only_log_revprop[] = { "svn:log", NULL };
    apr_array_header_t *revprops = NULL;
    if (lc.message_only) {
        revprops = apr_array_make(s->scratch, 1, sizeof(const char *));
        APR_ARRAY_PUSH(revprops, const char *) = "svn:log";
    }
    svn_error_t *e = svn_ra_get_log2(s->ra, paths, (svn_revnum_t)start_rev, (svn_revnum_t)end_rev, limit,
                                     discover_paths ? TRUE : FALSE, FALSE /* strict_node_history */,
                                     FALSE, revprops, log_receiver, &lc, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    lc.json += "]";
    char *out = sh_dup_cstr(lc.json.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

SHIM_EXPORT char *shim_dated_rev(void *sess_h, int64_t epoch_micros, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    svn_revnum_t rev = 0;
    svn_error_t *e = svn_ra_get_dated_revision(s->ra, &rev, (apr_time_t)epoch_micros, s->scratch);
    char *out = e ? NULL : sh_dup_cstr(std::to_string((long long)rev).c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_clear(s->scratch);
    return out;
}

SHIM_EXPORT char *shim_proplist(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    apr_hash_t *props = NULL;
    svn_error_t *e = NULL;
    // Determine node kind via stat (or dirent); use stat on session path
    svn_dirent_t *dent = NULL;
    e = svn_ra_stat(s->ra, srel.c_str(), (svn_revnum_t)rev, &dent, s->scratch);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    if (dent && dent->kind == svn_node_file) {
        e = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, NULL, NULL, &props, s->scratch);
        if (e) {
            svn_error_clear(e);
            svn_stringbuf_t *sb = svn_stringbuf_create_empty(s->scratch);
            e = svn_ra_get_file(s->ra, srel.c_str(), (svn_revnum_t)rev, svn_stream_from_stringbuf(sb, s->scratch), NULL, &props, s->scratch);
        }
    } else {
        e = svn_ra_get_dir2(s->ra, NULL, NULL, &props, srel.c_str(), (svn_revnum_t)rev, SVN_DIRENT_KIND, s->scratch);
    }
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_clear(s->scratch);
        return NULL;
    }
    std::string pj = "{";
    bool first = true;
    append_props_json(props, s->scratch, pj, first, true);
    pj += "}";
    char *out = sh_dup_cstr(pj.c_str());
    apr_pool_clear(s->scratch);
    return out;
}

static std::mutex &client_diff_mutex() {
    static std::mutex m;
    return m;
}

static svn_error_t *make_isolated_client_ctx(ShContext *ctx, apr_pool_t *tp, svn_client_ctx_t **out_ctx) {
    svn_client_ctx_t *c = NULL;
    apr_hash_t *cfg = NULL;
    SVN_ERR(svn_config_get_config(&cfg, ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(), tp));
    SVN_ERR(svn_client_create_context2(&c, cfg, tp));
    svn_config_t *cfg_c = (svn_config_t *)apr_hash_get(cfg, SVN_CONFIG_CATEGORY_CONFIG, APR_HASH_KEY_STRING);
    svn_auth_baton_t *ab = NULL;
    SVN_ERR(svn_cmdline_create_auth_baton2(&ab, ctx->non_interactive ? TRUE : FALSE,
                                          ctx->username.empty() ? NULL : ctx->username.c_str(),
                                          ctx->password.empty() ? NULL : ctx->password.c_str(),
                                          ctx->config_dir.empty() ? NULL : ctx->config_dir.c_str(),
                                          ctx->no_auth_cache ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, ctx->trust_all_certs ? TRUE : FALSE,
                                          ctx->trust_all_certs ? TRUE : FALSE, cfg_c, NULL, NULL, tp));
    c->auth_baton = ab;
    *out_ctx = c;
    return SVN_NO_ERROR;
}

SHIM_EXPORT char *shim_diff_urls(void *ctx_h, const char *url1, int64_t rev1, const char *url2, int64_t rev2,
                                int depth, int git_format, int ignore_props, int ignore_ancestry, char **err_out) {
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    ShContext *ctx = (ShContext *)ctx_h;
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) {
        if (err_out) *err_out = sh_format_err(ce);
        apr_pool_destroy(tp);
        return NULL;
    }
    svn_stringbuf_t *out_sb = svn_stringbuf_create_empty(tp);
    svn_stringbuf_t *err_sb = svn_stringbuf_create_empty(tp);
    svn_stream_t *out_st = svn_stream_from_stringbuf(out_sb, tp);
    svn_stream_t *err_st = svn_stream_from_stringbuf(err_sb, tp);
    svn_opt_revision_t r1, r2;
    sh_make_opt_rev(&r1, (svn_revnum_t)rev1, true);
    sh_make_opt_rev(&r2, (svn_revnum_t)rev2, true);
    svn_boolean_t diff_ignore_anc = (strcmp(url1, url2) != 0) ? TRUE : FALSE;
    if (ignore_ancestry >= 0) diff_ignore_anc = ignore_ancestry ? TRUE : FALSE;
    svn_error_t *e = svn_client_diff7(NULL, url1, &r1, url2, &r2, NULL,
                                      (svn_depth_t)depth, diff_ignore_anc, FALSE, FALSE, FALSE, FALSE,
                                      ignore_props ? TRUE : FALSE, FALSE,
                                      git_format ? TRUE : FALSE, TRUE, "UTF-8", out_st, err_st, NULL, client_ctx, tp);
    char *res = e ? NULL : sh_dup_buf(out_sb->data, out_sb->len, NULL);
    if (e && err_out) *err_out = sh_format_err(e);
    if (e) svn_error_clear(e);
    apr_pool_destroy(tp);
    return res;
}

SHIM_EXPORT char *shim_diff_change(void *ctx_h, const char *url, int64_t rev, int depth, int git_format, char **err_out) {
    return shim_diff_urls(ctx_h, url, rev - 1, url, rev, depth, git_format, 0, -1, err_out);
}

namespace {

struct DiffSumCollector {
    std::string json = "[";
    bool first = true;
    size_t count = 0;
    size_t file_count = 0;
};

svn_error_t *diff_sum_receiver(const svn_client_diff_summarize_t *s, void *baton, apr_pool_t *pool) {
    DiffSumCollector *dc = (DiffSumCollector *)baton;
    if (!s) return SVN_NO_ERROR;
    if (dc->json.size() > 32 * 1024 * 1024) {
        return svn_error_create(SVN_ERR_CANCELLED, NULL, "diff summary too large");
    }
    if (!dc->first) dc->json += ",";
    dc->first = false;
    dc->count++;
    const char *kind_s = "modified";
    if (s->summarize_kind == svn_client_diff_summarize_kind_added) kind_s = "added";
    else if (s->summarize_kind == svn_client_diff_summarize_kind_deleted) kind_s = "deleted";
    if (s->node_kind != svn_node_dir) dc->file_count++;
    dc->json += "{\"path\":" + sh_json_escape(s->path ? s->path : "")
        + ",\"kind\":\"" + kind_s + "\""
        + ",\"node_kind\":" + std::to_string((int)s->node_kind)
        + ",\"prop_changed\":" + (s->prop_changed ? "true" : "false") + "}";
    (void)pool;
    return SVN_NO_ERROR;
}

struct TimeoutBaton {
    std::atomic<int> cancelled;
};

svn_error_t *timeout_cancel_func(void *baton) {
    TimeoutBaton *tb = (TimeoutBaton *)baton;
    if (tb && tb->cancelled.load(std::memory_order_relaxed) != 0) {
        return svn_error_create(SVN_ERR_CANCELLED, NULL, "operation timed out");
    }
    return SVN_NO_ERROR;
}

} // namespace

SHIM_EXPORT char *shim_diff_summarize(void *ctx_h, const char *url1, int64_t rev1, const char *url2, int64_t rev2,
                                      int depth, int ignore_ancestry, int timeout_ms, char **err_out) {
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    ShContext *ctx = (ShContext *)ctx_h;
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) {
        if (err_out) *err_out = sh_format_err(ce);
        apr_pool_destroy(tp);
        return NULL;
    }
    svn_opt_revision_t r1, r2;
    sh_make_opt_rev(&r1, (svn_revnum_t)rev1, true);
    sh_make_opt_rev(&r2, (svn_revnum_t)rev2, true);

    TimeoutBaton tb;
    tb.cancelled.store(0, std::memory_order_relaxed);
    std::atomic<bool> done{false};
    std::thread timer([&]() {
        int ms = timeout_ms > 0 ? timeout_ms : 30000;
        int slices = (ms + 24) / 25;
        for (int i = 0; i < slices; i++) {
            std::this_thread::sleep_for(std::chrono::milliseconds(25));
            if (done.load(std::memory_order_relaxed)) return;
        }
        tb.cancelled.store(1, std::memory_order_relaxed);
    });

    client_ctx->cancel_func = timeout_cancel_func;
    client_ctx->cancel_baton = &tb;

    DiffSumCollector dc;
    svn_error_t *e = svn_client_diff_summarize2(url1, &r1, url2, &r2, (svn_depth_t)depth,
                                                ignore_ancestry ? TRUE : FALSE, NULL,
                                                diff_sum_receiver, &dc, client_ctx, tp);

    done.store(true, std::memory_order_relaxed);
    timer.join();

    dc.json += "]";
    std::string out = "{\"count\":" + std::to_string(dc.count)
        + ",\"file_count\":" + std::to_string(dc.file_count)
        + ",\"items\":" + dc.json + "}";
    char *res = e ? NULL : sh_dup_cstr(out.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    if (e) svn_error_clear(e);
    apr_pool_destroy(tp);
    return res;
}

SHIM_EXPORT char *shim_merge3(const char *base_data, size_t base_len, const char *local_data, size_t local_len,
                             const char *their_data, size_t their_len, int ignore_ws, int *out_conflicts,
                             size_t *out_len, char **err_out) {
    apr_pool_t *tp = NULL;
    apr_pool_create(&tp, NULL);
    svn_string_t *b = svn_string_ncreate(base_data ? base_data : "", base_len, tp);
    svn_string_t *m = svn_string_ncreate(local_data ? local_data : "", local_len, tp);
    svn_string_t *t = svn_string_ncreate(their_data ? their_data : "", their_len, tp);
    svn_diff_file_options_t *opts = svn_diff_file_options_create(tp);
    if (ignore_ws) {
        opts->ignore_space = svn_diff_file_ignore_space_change;
        opts->ignore_eol_style = TRUE;
    }
    svn_diff_t *diff = NULL;
    svn_error_t *e = svn_diff_mem_string_diff3(&diff, b, m, t, opts, tp);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(tp);
        return NULL;
    }
    if (out_conflicts) *out_conflicts = svn_diff_contains_conflicts(diff) ? 1 : 0;
    svn_stringbuf_t *out_sb = svn_stringbuf_create_empty(tp);
    svn_stream_t *out_st = svn_stream_from_stringbuf(out_sb, tp);
    e = svn_diff_mem_string_output_merge3(out_st, diff, b, m, t,
                                          "||||||| BASE", "<<<<<<< TARGET", ">>>>>>> SOURCE", "=======",
                                          svn_diff_conflict_display_modified_latest, NULL, NULL, tp);
    char *res = e ? NULL : sh_dup_buf(out_sb->data, out_sb->len, out_len);
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return res;
}

SHIM_EXPORT char *shim_diff_strings(const char *a_data, size_t a_len, const char *b_data, size_t b_len,
                                    const char *label_a, const char *label_b, char **err_out) {
    apr_pool_t *tp = NULL;
    apr_pool_create(&tp, NULL);
    svn_string_t *a = svn_string_ncreate(a_data ? a_data : "", a_len, tp);
    svn_string_t *b = svn_string_ncreate(b_data ? b_data : "", b_len, tp);
    svn_diff_file_options_t *opts = svn_diff_file_options_create(tp);
    svn_diff_t *diff = NULL;
    svn_error_t *e = svn_diff_mem_string_diff(&diff, a, b, opts, tp);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(tp);
        return NULL;
    }
    svn_stringbuf_t *out_sb = svn_stringbuf_create_empty(tp);
    svn_stream_t *out_st = svn_stream_from_stringbuf(out_sb, tp);
    e = svn_diff_mem_string_output_unified3(out_st, diff, TRUE, NULL,
                                            label_a ? label_a : "base", label_b ? label_b : "modified",
                                            "UTF-8", a, b, -1, NULL, NULL, tp);
    char *res = e ? NULL : sh_dup_buf(out_sb->data, out_sb->len, NULL);
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return res;
}

SHIM_EXPORT char *shim_blame(void *ctx_h, const char *url, int64_t peg_rev, int64_t start_rev, int64_t end_rev, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    std::string js = "[";
    svn_opt_revision_t peg, start, end;
    sh_make_opt_rev(&peg, (svn_revnum_t)peg_rev, true);
    sh_make_opt_rev(&start, start_rev >= 0 ? (svn_revnum_t)start_rev : 0, false);
    if (start_rev < 0) { start.kind = svn_opt_revision_number; start.value.number = 0; }
    sh_make_opt_rev(&end, (svn_revnum_t)end_rev, true);
    svn_diff_file_options_t *opts = svn_diff_file_options_create(tp);
    svn_revnum_t sr = 0, er = 0;
    svn_error_t *e = svn_client_blame6(&sr, &er, url, &peg, &start, &end, opts, TRUE, FALSE, blame_receiver4, &js, client_ctx, tp);
    js += "]";
    char *res = e ? NULL : sh_dup_cstr(js.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return res;
}

// Mergeinfo: returns JSON of mergeinfo string on target URL
SHIM_EXPORT char *shim_mergeinfo_get(void *sess_h, const char *path, int64_t rev, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    std::string srel, rrel;
    if (!sh_resolve_url_to_relpaths(s, path ? path : "", srel, rrel, s->scratch)) {
        apr_pool_clear(s->scratch);
        if (err_out) *err_out = sh_dup_cstr("Path is outside session URL");
        return NULL;
    }
    apr_array_header_t *paths = apr_array_make(s->scratch, 1, sizeof(const char *));
    APR_ARRAY_PUSH(paths, const char *) = apr_pstrdup(s->scratch, srel.c_str());
    apr_hash_t *catalog = NULL;
    svn_error_t *e = svn_ra_get_mergeinfo(s->ra, &catalog, paths, (svn_revnum_t)rev, svn_mergeinfo_inherited, FALSE, s->scratch);
    if (e) { if (err_out) *err_out = sh_format_err(e); apr_pool_clear(s->scratch); return NULL; }
    std::string js = "{";
    bool first = true;
    if (catalog) {
        apr_hash_index_t *hi;
        for (hi = apr_hash_first(s->scratch, catalog); hi; hi = apr_hash_next(hi)) {
            const void *k = NULL; void *v = NULL;
            apr_hash_this(hi, &k, NULL, &v);
            svn_string_t *mistr = NULL;
            if (svn_mergeinfo_to_string(&mistr, (svn_mergeinfo_t)v, s->scratch) == SVN_NO_ERROR && mistr) {
                if (!first) js += ",";
                first = false;
                js += sh_json_escape(k ? (const char *)k : "") + ":" + sh_json_escape(std::string(mistr->data, mistr->len));
            }
        }
    }
    js += "}";
    char *res = sh_dup_cstr(js.c_str());
    apr_pool_clear(s->scratch);
    return res;
}

// Mergeinfo log (eligible = 0, merged = 1) using official svn_client_mergeinfo_log2 with timeout-friendly parameters
SHIM_EXPORT char *shim_mergeinfo_log(void *ctx_h, const char *src_url, const char *tgt_url, int finding_merged, int limit, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    LogCollector lc;
    svn_opt_revision_t peg_s, peg_t, sstart, send;
    sh_make_opt_rev(&peg_s, -1, true);
    sh_make_opt_rev(&peg_t, -1, true);
    memset(&sstart, 0, sizeof(sstart)); sstart.kind = svn_opt_revision_unspecified;
    memset(&send, 0, sizeof(send)); send.kind = svn_opt_revision_unspecified;
    svn_error_t *e = svn_client_mergeinfo_log2(finding_merged ? TRUE : FALSE, tgt_url, &peg_t, src_url, &peg_s,
                                               &sstart, &send, log_receiver, &lc, FALSE /* discover_changed_paths */,
                                               svn_depth_infinity, NULL, client_ctx, tp);
    lc.json += "]";
    char *res = e ? NULL : sh_dup_cstr(lc.json.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    (void)limit;
    return res;
}

// ---------------- Minimal sparse WC operations for native svn merge / patch / checkout ----------------

// Checkout URL with given depth into local_abs_path. Returns revision string or null on error.
SHIM_EXPORT char *shim_wc_checkout(void *ctx_h, const char *url, const char *local_abs_path, int depth, int64_t rev, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    svn_opt_revision_t orev, peg;
    sh_make_opt_rev(&orev, (svn_revnum_t)rev, true);
    peg = orev;
    svn_revnum_t result_rev = 0;
    svn_error_t *e = svn_client_checkout3(&result_rev, url, local_abs_path, &peg, &orev, (svn_depth_t)depth, TRUE, FALSE, client_ctx, tp);
    char *out = e ? NULL : sh_dup_cstr(std::to_string((long long)result_rev).c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_wc_update(void *ctx_h, const char **paths, int n_paths, int depth, int sticky_depth, int make_parents, int64_t rev, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    apr_array_header_t *arr = apr_array_make(tp, n_paths > 0 ? n_paths : 1, sizeof(const char *));
    for (int i = 0; i < n_paths; i++) APR_ARRAY_PUSH(arr, const char *) = paths[i];
    svn_opt_revision_t orev;
    sh_make_opt_rev(&orev, (svn_revnum_t)rev, true);
    apr_array_header_t *res_revs = NULL;
    svn_error_t *e = svn_client_update4(&res_revs, arr, &orev, (svn_depth_t)depth, sticky_depth ? TRUE : FALSE,
                                        TRUE, TRUE, TRUE, make_parents ? TRUE : FALSE, client_ctx, tp);
    std::string js = "[";
    if (res_revs) {
        for (int i = 0; i < res_revs->nelts; i++) {
            if (i) js += ",";
            js += std::to_string((long long)APR_ARRAY_IDX(res_revs, i, svn_revnum_t));
        }
    }
    js += "]";
    char *out = e ? NULL : sh_dup_cstr(js.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

// Merge revision ranges from src_url into target_wcpath.
// ranges_pairs: array of pairs [start, end, start, end...] (each -c R is represented as (R-1, R) for forward merge)
SHIM_EXPORT char *shim_wc_merge_ranges(void *ctx_h, const char *src_url, const int64_t *ranges_pairs, int n_pairs,
                                       const char *target_wcpath, int depth, int dry_run, int ignore_mergeinfo, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    apr_array_header_t *ranges = NULL;
    if (n_pairs > 0) {
        ranges = apr_array_make(tp, n_pairs, sizeof(svn_opt_revision_range_t *));
        for (int i = 0; i < n_pairs; i++) {
            svn_opt_revision_range_t *r = (svn_opt_revision_range_t *)apr_pcalloc(tp, sizeof(svn_opt_revision_range_t));
            r->start.kind = svn_opt_revision_number; r->start.value.number = (svn_revnum_t)ranges_pairs[i * 2];
            r->end.kind = svn_opt_revision_number; r->end.value.number = (svn_revnum_t)ranges_pairs[i * 2 + 1];
            APR_ARRAY_PUSH(ranges, svn_opt_revision_range_t *) = r;
        }
    }
    svn_opt_revision_t peg;
    sh_make_opt_rev(&peg, -1, true);
    svn_error_t *e = svn_client_merge_peg5(src_url, ranges, &peg, target_wcpath, (svn_depth_t)depth,
                                          ignore_mergeinfo ? TRUE : FALSE /* ignore_mergeinfo */,
                                          TRUE /* diff_ignore_ancestry for unrelated file paths */,
                                          FALSE /* force_delete */, FALSE /* record_only */,
                                          dry_run ? TRUE : FALSE, TRUE /* allow_mixed_rev */,
                                          NULL, client_ctx, tp);
    char *out = e ? NULL : sh_dup_cstr("{\"ok\":true}");
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_wc_status(void *ctx_h, const char *path, int depth, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    std::string js = "[";
    svn_opt_revision_t rev;
    sh_make_opt_rev(&rev, -1, false); rev.kind = svn_opt_revision_working;
    svn_revnum_t rr = 0;
    svn_error_t *e = svn_client_status6(&rr, client_ctx, path, &rev, (svn_depth_t)depth, TRUE, FALSE, TRUE, FALSE,
                                        TRUE, FALSE, NULL, status_receiver, &js, tp);
    js += "]";
    char *out = e ? NULL : sh_dup_cstr(js.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

// Commit explicit paths in WC (files + dirs for mergeinfo props), returns commit JSON
SHIM_EXPORT char *shim_wc_commit(void *ctx_h, const char **paths, int n_paths, const char *log_msg, int depth, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    apr_array_header_t *arr = apr_array_make(tp, n_paths > 0 ? n_paths : 1, sizeof(const char *));
    for (int i = 0; i < n_paths; i++) APR_ARRAY_PUSH(arr, const char *) = paths[i];
    client_ctx->log_msg_func3 = wc_log_msg_func3;
    client_ctx->log_msg_baton3 = (void *)log_msg;
    struct Info { long long rev; std::string author, date; } info = {-1, "", ""};
    svn_error_t *e = svn_client_commit6(arr, (svn_depth_t)depth, FALSE, FALSE, TRUE, FALSE, FALSE, NULL, NULL, commit_info_cb, &info, client_ctx, tp);
    std::string js = "{\"committed\":" + std::string(e ? "false" : "true");
    js += ",\"revision\":" + std::to_string(info.rev);
    js += ",\"author\":" + sh_json_escape(info.author);
    js += ",\"date\":" + sh_json_escape(info.date) + "}";
    char *out = e ? NULL : sh_dup_cstr(js.c_str());
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_wc_revert(void *ctx_h, const char *path, int recursive, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    apr_array_header_t *arr = apr_array_make(tp, 1, sizeof(const char *));
    APR_ARRAY_PUSH(arr, const char *) = path;
    svn_error_t *e = svn_client_revert2(arr, recursive ? svn_depth_infinity : svn_depth_empty, NULL, client_ctx, tp);
    char *out = e ? NULL : sh_dup_cstr("{\"ok\":true}");
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_wc_cleanup(void *ctx_h, const char *path, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    svn_error_t *e = svn_client_cleanup(path, client_ctx, tp);
    char *out = e ? NULL : sh_dup_cstr("{\"ok\":true}");
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_wc_resolve_paths(void *ctx_h, const char **paths, int n_paths, const char *choice, char **err_out) {
    ShContext *ctx = (ShContext *)ctx_h;
    std::lock_guard<std::mutex> lk(client_diff_mutex());
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_client_ctx_t *client_ctx = NULL;
    svn_error_t *ce = make_isolated_client_ctx(ctx, tp, &client_ctx);
    if (ce) { if (err_out) *err_out = sh_format_err(ce); apr_pool_destroy(tp); return NULL; }
    svn_wc_conflict_choice_t cc = svn_wc_conflict_choose_merged; // --accept working / merged current working file
    if (choice) {
        if (strcmp(choice, "working") == 0 || strcmp(choice, "merged") == 0) cc = svn_wc_conflict_choose_merged;
        else if (strcmp(choice, "mine-full") == 0 || strcmp(choice, "mine_full") == 0) cc = svn_wc_conflict_choose_mine_full;
        else if (strcmp(choice, "theirs-full") == 0 || strcmp(choice, "theirs_full") == 0) cc = svn_wc_conflict_choose_theirs_full;
        else if (strcmp(choice, "base") == 0) cc = svn_wc_conflict_choose_base;
    }
    for (int i = 0; i < n_paths; i++) {
        // Use depth infinity so resolving a dir resolves its conflicted children too
        svn_error_t *e = svn_client_resolve(paths[i], svn_depth_infinity, cc, client_ctx, tp);
        if (e) {
            if (err_out) *err_out = sh_format_err(e);
            apr_pool_destroy(tp);
            return NULL;
        }
    }
    char *out = sh_dup_cstr("{\"ok\":true}");
    apr_pool_destroy(tp);
    return out;
}

SHIM_EXPORT char *shim_mergeinfo_add_revs(const char *existing_mergeinfo, const char *src_repo_relpath, const int64_t *revs, int n_revs, char **err_out) {
    apr_pool_t *tp = NULL;
    apr_pool_create(&tp, NULL);
    svn_mergeinfo_t existing = NULL;
    if (existing_mergeinfo && existing_mergeinfo[0]) {
        svn_error_t *e = svn_mergeinfo_parse(&existing, existing_mergeinfo, tp);
        if (e) {
            if (err_out) *err_out = sh_format_err(e);
            apr_pool_destroy(tp);
            return NULL;
        }
    }
    svn_stringbuf_t *path_key_sb = svn_stringbuf_create("/", tp);
    svn_stringbuf_appendcstr(path_key_sb, src_repo_relpath ? src_repo_relpath : "");
    const char *key = apr_pstrdup(tp, path_key_sb->data);

    apr_array_header_t *new_ranges = apr_array_make(tp, n_revs > 0 ? n_revs : 1, sizeof(svn_merge_range_t *));
    for (int i = 0; i < n_revs; i++) {
        svn_merge_range_t *r = (svn_merge_range_t *)apr_pcalloc(tp, sizeof(svn_merge_range_t));
        r->start = (svn_revnum_t)(revs[i] - 1);
        r->end = (svn_revnum_t)revs[i];
        r->inheritable = TRUE;
        APR_ARRAY_PUSH(new_ranges, svn_merge_range_t *) = r;
    }
    // svn_sort_compare_ranges via public svn_sort_compare_ranges symbol
    qsort(new_ranges->elts, (size_t)new_ranges->nelts, sizeof(void *), [](const void *pa, const void *pb) -> int {
        const svn_merge_range_t *a = *(const svn_merge_range_t *const *)pa;
        const svn_merge_range_t *b = *(const svn_merge_range_t *const *)pb;
        if (a->start < b->start) return -1;
        if (a->start > b->start) return 1;
        if (a->end < b->end) return -1;
        if (a->end > b->end) return 1;
        return 0;
    });
    // Compact adjacent ranges manually
    apr_array_header_t *compacted = apr_array_make(tp, n_revs > 0 ? n_revs : 1, sizeof(svn_merge_range_t *));
    for (int i = 0; i < new_ranges->nelts; i++) {
        svn_merge_range_t *cur = APR_ARRAY_IDX(new_ranges, i, svn_merge_range_t *);
        if (compacted->nelts > 0) {
            svn_merge_range_t *last = APR_ARRAY_IDX(compacted, compacted->nelts - 1, svn_merge_range_t *);
            if (cur->start <= last->end && cur->inheritable == last->inheritable) {
                if (cur->end > last->end) last->end = cur->end;
                continue;
            }
        }
        APR_ARRAY_PUSH(compacted, svn_merge_range_t *) = svn_merge_range_dup(cur, tp);
    }

    svn_mergeinfo_t delta = apr_hash_make(tp);
    apr_hash_set(delta, key, APR_HASH_KEY_STRING, compacted);

    if (!existing) existing = apr_hash_make(tp);
    svn_error_t *e = svn_mergeinfo_merge(existing, delta, tp);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(tp);
        return NULL;
    }
    svn_string_t *out_str = NULL;
    e = svn_mergeinfo_to_string(&out_str, existing, tp);
    char *res = e ? NULL : sh_dup_buf(out_str->data, out_str->len, NULL);
    if (e && err_out) *err_out = sh_format_err(e);
    apr_pool_destroy(tp);
    return res;
}

// Given a candidate revision list, filter out those already merged according to existing svn:mergeinfo string.
// Writes an array of eligible revisions into out_revs (max n_revs), returns count or -1 on error.
SHIM_EXPORT int shim_mergeinfo_filter_eligible(const char *existing_mergeinfo, const char *src_repo_relpath, const int64_t *cand_revs, int n_cand, int64_t *out_revs, char **err_out) {
    apr_pool_t *tp = NULL;
    apr_pool_create(&tp, NULL);
    svn_mergeinfo_t existing = NULL;
    if (existing_mergeinfo && existing_mergeinfo[0]) {
        svn_error_t *e = svn_mergeinfo_parse(&existing, existing_mergeinfo, tp);
        if (e) {
            if (err_out) *err_out = sh_format_err(e);
            apr_pool_destroy(tp);
            return -1;
        }
    }
    std::string key_str = std::string("/") + (src_repo_relpath ? src_repo_relpath : "");
    const char *key = apr_pstrdup(tp, key_str.c_str());
    svn_rangelist_t *merged_ranges = NULL;
    if (existing) {
        merged_ranges = (svn_rangelist_t *)apr_hash_get(existing, key, APR_HASH_KEY_STRING);
    }
    // Also build ranges from explicit input candidates so we can use rangelist diff/sort helpers
    int n_out = 0;
    for (int i = 0; i < n_cand; i++) {
        svn_revnum_t rev = (svn_revnum_t)cand_revs[i];
        if (!merged_ranges || merged_ranges->nelts == 0) {
            out_revs[n_out++] = cand_revs[i];
            continue;
        }
        bool already = false;
        for (int j = 0; j < merged_ranges->nelts; j++) {
            svn_merge_range_t *r = APR_ARRAY_IDX(merged_ranges, j, svn_merge_range_t *);
            if (r->start < rev && rev <= r->end) { already = true; break; }
        }
        if (!already) out_revs[n_out++] = cand_revs[i];
    }
    apr_pool_destroy(tp);
    return n_out;
}

SHIM_EXPORT char *shim_rev_prop_get(void *sess_h, int64_t rev, const char *name,
                                    size_t *out_len, int *found_out, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    if (out_len) *out_len = 0;
    if (found_out) *found_out = 0;
    if (rev < 0) {
        if (err_out) *err_out = sh_dup_cstr("revision must be >= 0");
        return NULL;
    }
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_string_t *val = NULL;
    svn_error_t *e = svn_ra_rev_prop(s->ra, (svn_revnum_t)rev, name ? name : SVN_PROP_REVISION_LOG, &val, tp);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(tp);
        return NULL;
    }
    if (!val) {
        apr_pool_destroy(tp);
        return sh_dup_cstr("");
    }
    char *buf = (char *)sh_dup_buf(val->data, val->len, out_len);
    if (found_out) *found_out = 1;
    apr_pool_destroy(tp);
    return buf;
}

SHIM_EXPORT int shim_rev_prop_set(void *sess_h, int64_t rev, const char *name,
                                  const char *value_data, size_t value_len,
                                  int has_old, const char *old_data, size_t old_len,
                                  char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    if (rev < 0) {
        if (err_out) *err_out = sh_dup_cstr("revision must be >= 0");
        return -1;
    }
    apr_pool_t *tp = svn_pool_create(NULL);
    svn_string_t *val = value_data ? svn_string_ncreate(value_data, value_len, tp) : NULL;
    const svn_string_t *old_holder = NULL;
    const svn_string_t *const *old_pp = NULL;
    if (has_old) {
        svn_string_t *old_s = old_data ? svn_string_ncreate(old_data, old_len, tp) : NULL;
        old_holder = old_s;
        old_pp = &old_holder;
        svn_boolean_t has_cap = FALSE;
        svn_error_t *ce = svn_ra_has_capability(s->ra, &has_cap, SVN_RA_CAPABILITY_ATOMIC_REVPROPS, tp);
        if (ce) { svn_error_clear(ce); has_cap = FALSE; }
        if (!has_cap) old_pp = NULL;
    }
    svn_error_t *e = svn_ra_change_rev_prop2(s->ra, (svn_revnum_t)rev, name ? name : SVN_PROP_REVISION_LOG, old_pp, val, tp);
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
        apr_pool_destroy(tp);
        return -1;
    }
    apr_pool_destroy(tp);
    return 0;
}

} // extern "C"
