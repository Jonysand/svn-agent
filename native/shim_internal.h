#pragma once
#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <string>
#include <vector>
#include <map>
#include <set>
#include <algorithm>
#include <mutex>
#include <functional>

#include <apr_general.h>
#include <apr_pools.h>
#include <apr_hash.h>
#include <apr_tables.h>
#include <apr_strings.h>
#include <apr_time.h>
#include <apr_file_io.h>

#include <svn_types.h>
#include <svn_pools.h>
#include <svn_error.h>
#include <svn_ra.h>
#include <svn_client.h>
#include <svn_config.h>
#include <svn_auth.h>
#include <svn_cmdline.h>
#include <svn_string.h>
#include <svn_io.h>
#include <svn_delta.h>
#include <svn_diff.h>
#include <svn_checksum.h>
#include <svn_mergeinfo.h>
#include <svn_props.h>
#include <svn_subst.h>
#include <svn_opt.h>
#include <svn_path.h>
#include <svn_dirent_uri.h>
#include <svn_wc.h>
#include <svn_version.h>

#ifdef _WIN32
#include <svn_editor.h>
extern "C" {
svn_error_t *svn_ra__register_editor_shim_callbacks(svn_ra_session_t *session, svn_delta_shim_callbacks_t *callbacks);
svn_delta_shim_callbacks_t *svn_client__get_shim_callbacks(svn_wc_context_t *wc_ctx, apr_hash_t *relpath_map, apr_pool_t *result_pool);
const svn_version_t *svn_subr_version(void);
}
#include <windows.h>
#define SHIM_EXPORT extern "C" __declspec(dllexport)
#else
#define SHIM_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct ShContext {
    apr_pool_t *pool = nullptr;
    apr_hash_t *cfg = nullptr;
    svn_client_ctx_t *client_ctx = nullptr;
    std::string config_dir;
    std::string username;
    std::string password;
    bool non_interactive = true;
    bool trust_all_certs = false;
    bool no_auth_cache = false;
    // Serializes WC mutations and shared-state client operations.
    std::mutex client_mutex;
};

struct ShSession {
    apr_pool_t *pool = nullptr;
    apr_pool_t *scratch = nullptr;
    apr_hash_t *cfg = nullptr;
    svn_ra_session_t *ra = nullptr;
    std::string url;
    std::string config_dir;
    std::string username;
    std::string password;
    bool non_interactive = true;
    bool trust_all_certs = false;
    bool no_auth_cache = false;
};

std::once_flag &sh_init_flag();
std::mutex &global_open_mutex();
char *sh_format_err(svn_error_t *err);
char *sh_dup_cstr(const char *s);
char *sh_dup_buf(const char *data, size_t len, size_t *out_len = nullptr);
void sh_make_opt_rev(svn_opt_revision_t *r, svn_revnum_t revnum, bool head_if_invalid);
const char *sh_hash_str(apr_hash_t *h, const char *key);
std::string sh_json_escape(const std::string &in);

// Returns session-relative path for absolute URL; handles file://, http://, https:// and root session.
// out_session_rel: path relative to session's URL (no leading slash, "" if same as session URL).
// is_repo_root_path: path relative to repo root (no leading slash).
bool sh_resolve_url_to_relpaths(ShSession *s, const std::string &target, std::string &out_session_rel, std::string &out_repo_rel, apr_pool_t *pool);
