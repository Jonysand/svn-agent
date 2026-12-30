#include "shim_internal.h"

namespace {
enum {
    OP_PUT = 1,
    OP_MKDIR = 2,
    OP_RM = 3,
    OP_CP = 4,
    OP_FPROPSET = 5,
    OP_FPROPDEL = 6,
    OP_DPROPSET = 7,
    OP_DPROPDEL = 8,
    OP_CPDIR = 9
};

struct CommitItem {
    int kind = 0;
    std::string rel;         // repo-root-relative path (no leading slash)
    const char *data = NULL; // NULL means no content change (for CP) or props only
    size_t len = 0;
    int64_t base_rev = -1;   // optimistic lock: expected max created_rev
    const char *src_url = NULL;
    int64_t src_rev = -1;
    std::string prop_name;
    std::string prop_val;
    bool has_prop_val = false;
};

struct DirNode {
    std::string rel; // repo-root-relative dir path; "" for repo root
    bool need_create = false;
    apr_pool_t *pool = NULL;
    std::map<std::string, DirNode *> children; // key = child name (or full rel, let's use full rel for deterministic sort)
    std::vector<int> file_indices;             // indices into items whose file-parent is this dir
};

std::string parent_of(const std::string &rel) {
    size_t sl = rel.find_last_of('/');
    if (sl == std::string::npos) return "";
    return rel.substr(0, sl);
}

std::string basename_of(const std::string &rel) {
    size_t sl = rel.find_last_of('/');
    if (sl == std::string::npos) return rel;
    return rel.substr(sl + 1);
}

svn_error_t *remote_stat_cached(ShSession *s, const char *rel, apr_hash_t *cache, bool *found, svn_dirent_t **dent, apr_pool_t *pool) {
    *found = false;
    *dent = NULL;
    apr_ssize_t klen = (apr_ssize_t)strlen(rel);
    svn_dirent_t **cached = (svn_dirent_t **)apr_hash_get(cache, rel, klen);
    if (cached != NULL) {
        if (*cached == NULL) {
            *found = false;
            return SVN_NO_ERROR;
        }
        *dent = *cached;
        *found = true;
        return SVN_NO_ERROR;
    }
    svn_dirent_t *d = NULL;
    svn_error_t *e = svn_ra_stat(s->ra, rel, SVN_INVALID_REVNUM, &d, pool);
    if (e) {
        if (e->apr_err == SVN_ERR_FS_NOT_FOUND || e->apr_err == SVN_ERR_RA_DAV_PATH_NOT_FOUND) {
            svn_error_clear(e);
            svn_dirent_t **slot = (svn_dirent_t **)apr_palloc(pool, sizeof(svn_dirent_t *));
            *slot = NULL;
            apr_hash_set(cache, apr_pstrdup(pool, rel), klen, slot);
            return SVN_NO_ERROR;
        }
        return e;
    }
    svn_dirent_t **slot = (svn_dirent_t **)apr_palloc(pool, sizeof(svn_dirent_t *));
    if (d) {
        // duplicate into pool to outlive subpools
        *slot = svn_dirent_dup(d, pool);
        *dent = *slot;
        *found = true;
    } else {
        *slot = NULL;
        *found = false;
    }
    apr_hash_set(cache, apr_pstrdup(pool, rel), klen, slot);
    return SVN_NO_ERROR;
}

svn_error_t *push_fulltext(const char *data, size_t len, const svn_delta_editor_t *ed, void *fb, apr_pool_t *pool) {
    apr_pool_t *tp = svn_pool_create(pool);
    svn_stream_t *es = svn_stream_empty(tp);
    svn_stream_t *ts = svn_stream_from_stringbuf(svn_stringbuf_ncreate(data ? data : "", len, tp), tp);
    svn_txdelta_stream_t *txs = NULL;
    svn_txdelta(&txs, es, ts, tp);

    svn_txdelta_window_handler_t handler = NULL;
    void *hb = NULL;
    svn_error_t *e = ed->apply_textdelta(fb, NULL, tp, &handler, &hb);
    if (!e && handler) {
        svn_txdelta_window_t *win = NULL;
        do {
            win = NULL;
            e = svn_txdelta_next_window(&win, txs, tp);
            if (e) break;
            e = handler(win, hb);
            if (e) break;
        } while (win != NULL);
    }
    apr_pool_destroy(tp);
    return e;
}

struct CommitOut {
    long long rev = -1;
    std::string author, date;
    bool called = false;
};

svn_error_t *commit_cb(const svn_commit_info_t *ci, void *baton, apr_pool_t *pool) {
    CommitOut *o = (CommitOut *)baton;
    o->called = true;
    if (ci) {
        o->rev = (long long)ci->revision;
        o->author = ci->author ? ci->author : "";
        o->date = ci->date ? ci->date : "";
    }
    return SVN_NO_ERROR;
}

struct Driver {
    ShSession *s;
    const svn_delta_editor_t *ed;
    std::vector<CommitItem> &items;
    std::map<std::string, DirNode *> &all_dirs;
    apr_hash_t *stat_cache;
    apr_pool_t *pool;
};

svn_error_t *drive_dir(Driver *drv, DirNode *dn, void *parent_baton, void *opened_root_baton) {
    apr_pool_t *dpool = dn->pool;
    void *my_b = parent_baton;
    bool is_root = (dn->rel.empty());
    svn_error_t *e = NULL;

    if (is_root) {
        my_b = opened_root_baton;
    } else if (dn->need_create) {
        e = drv->ed->add_directory(dn->rel.c_str(), parent_baton, NULL, SVN_INVALID_REVNUM, dpool, &my_b);
        if (e) return e;
    } else {
        e = drv->ed->open_directory(dn->rel.c_str(), parent_baton, SVN_INVALID_REVNUM, dpool, &my_b);
        if (e) return e;
    }

    // 1. Directory props on this dir (must precede subdir opens)
    for (size_t i = 0; i < drv->items.size(); i++) {
        CommitItem &it = drv->items[i];
        if ((it.kind == OP_DPROPSET || it.kind == OP_DPROPDEL) && it.rel == dn->rel) {
            svn_string_t *val = it.has_prop_val ? svn_string_ncreate(it.prop_val.data(), it.prop_val.size(), dpool) : NULL;
            e = drv->ed->change_dir_prop(my_b, it.prop_name.c_str(), val, dpool);
            if (e) return e;
        }
    }

    // Collect paths explicitly scheduled for deletion (RM) so we never try to open_directory them first!
    std::set<std::string> rm_targets;
    for (size_t i = 0; i < drv->items.size(); i++) {
        if (drv->items[i].kind == OP_RM) rm_targets.insert(drv->items[i].rel);
    }
    // 2. Child directories (open/add) that are not being deleted in this commit
    for (auto &kv : dn->children) {
        if (rm_targets.count(kv.second->rel)) continue;
        e = drive_dir(drv, kv.second, my_b, NULL);
        if (e) return e;
    }

    // 3. RM operations (files in this dir + child dir deletions explicitly requested via RM on dirs)
    // Explicit RM on directories that were not marked need_create:
    for (size_t i = 0; i < drv->items.size(); i++) {
        CommitItem &it = drv->items[i];
        if (it.kind != OP_RM) continue;
        std::string prel = parent_of(it.rel);
        if (prel != dn->rel) continue;
        bool found = false;
        svn_dirent_t *dent = NULL;
        e = remote_stat_cached(drv->s, it.rel.c_str(), drv->stat_cache, &found, &dent, dpool);
        if (e) return e;
        if (!found) return svn_error_createf(SVN_ERR_FS_NOT_FOUND, NULL, "Cannot delete non-existent '%s'", it.rel.c_str());
        if (it.base_rev >= 0 && dent->created_rev > it.base_rev) {
            return svn_error_createf(SVN_ERR_RA_OUT_OF_DATE, NULL,
                                     "Out of date on delete: '%s' changed in r%ld after base r%ld",
                                     it.rel.c_str(), (long)dent->created_rev, (long)it.base_rev);
        }
        e = drv->ed->delete_entry(it.rel.c_str(), dent->created_rev, my_b, dpool);
        if (e) return e;
    }

    // 4 + 5. Merge PUT / CP and file property changes for the SAME file into ONE open/add -> props -> close cycle.
    // Subversion's commit editor forbids opening/closing the same file twice in one transaction (and re-opening a
    // file just added via add_file in this txn fails with "path not found").
    std::set<std::string> seen_files;
    std::vector<std::string> ordered_files;
    for (size_t idx = 0; idx < dn->file_indices.size(); idx++) {
        const CommitItem &it = drv->items[dn->file_indices[idx]];
        if (it.kind == OP_PUT || it.kind == OP_CP || it.kind == OP_FPROPSET || it.kind == OP_FPROPDEL) {
            if (seen_files.insert(it.rel).second) ordered_files.push_back(it.rel);
        }
    }

    for (const std::string &frel : ordered_files) {
        // Locate content op (PUT/CP) if any for this file
        int content_op_idx = -1;
        for (size_t idx = 0; idx < dn->file_indices.size(); idx++) {
            int item_idx = dn->file_indices[idx];
            const CommitItem &it = drv->items[item_idx];
            if (it.rel == frel && (it.kind == OP_PUT || it.kind == OP_CP)) {
                if (content_op_idx >= 0) {
                    return svn_error_createf(SVN_ERR_BAD_FILENAME, NULL,
                                             "Duplicate content operation (PUT/CP) for '%s' in one commit", frel.c_str());
                }
                content_op_idx = item_idx;
            }
        }

        bool found = false;
        svn_dirent_t *dent = NULL;
        e = remote_stat_cached(drv->s, frel.c_str(), drv->stat_cache, &found, &dent, dpool);
        if (e) return e;

        void *fb = NULL;
        if (content_op_idx >= 0) {
            CommitItem &it = drv->items[content_op_idx];
            if (it.kind == OP_CP && it.src_url) {
                if (found) {
                    e = drv->ed->delete_entry(frel.c_str(), dent->created_rev, my_b, dpool);
                    if (e) return e;
                }
                e = drv->ed->add_file(frel.c_str(), my_b, it.src_url, (svn_revnum_t)it.src_rev, dpool, &fb);
                if (!e && it.data != NULL) {
                    e = push_fulltext(it.data, it.len, drv->ed, fb, dpool);
                }
            } else {
                // PUT (also used if CP has payload and src_url null)
                if (found) {
                    if (it.base_rev >= 0 && dent->created_rev > it.base_rev) {
                        return svn_error_createf(SVN_ERR_RA_OUT_OF_DATE, NULL,
                                                 "Out of date: '%s' modified in r%ld after your base r%ld",
                                                 frel.c_str(), (long)dent->created_rev, (long)it.base_rev);
                    }
                    svn_revnum_t open_rev = (it.base_rev >= 0) ? (svn_revnum_t)it.base_rev : dent->created_rev;
                    e = drv->ed->open_file(frel.c_str(), my_b, open_rev, dpool, &fb);
                } else {
                    if (it.base_rev >= 0) {
                        return svn_error_createf(SVN_ERR_FS_NOT_FOUND, NULL,
                                                 "Out of date: '%s' expected at base r%ld but does not exist (deleted?)", frel.c_str(), (long)it.base_rev);
                    }
                    e = drv->ed->add_file(frel.c_str(), my_b, NULL, SVN_INVALID_REVNUM, dpool, &fb);
                }
                if (!e && it.data != NULL) {
                    e = push_fulltext(it.data, it.len, drv->ed, fb, dpool);
                }
            }
        } else {
            // Property-only change on an existing file
            if (!found) {
                return svn_error_createf(SVN_ERR_FS_NOT_FOUND, NULL, "Cannot propset non-existent '%s'", frel.c_str());
            }
            e = drv->ed->open_file(frel.c_str(), my_b, dent->created_rev, dpool, &fb);
        }
        if (e) return e;

        // Apply all property changes for this file within the single open file handle
        for (size_t idx = 0; idx < dn->file_indices.size(); idx++) {
            CommitItem &it = drv->items[dn->file_indices[idx]];
            if (it.rel != frel) continue;
            if (it.kind != OP_FPROPSET && it.kind != OP_FPROPDEL) continue;
            svn_string_t *val = it.has_prop_val ? svn_string_ncreate(it.prop_val.data(), it.prop_val.size(), dpool) : NULL;
            e = drv->ed->change_file_prop(fb, it.prop_name.c_str(), val, dpool);
            if (e) return e;
        }

        e = drv->ed->close_file(fb, NULL, dpool);
        if (e) return e;
    }

    if (!is_root) {
        e = drv->ed->close_directory(my_b, dpool);
        if (e) return e;
    }
    return SVN_NO_ERROR;
}

} // namespace

extern "C" {

SHIM_EXPORT char *shim_commit_ops(void *sess_h, const char *log_msg,
                                  int n_ops, const int *op_kinds, const char **paths,
                                  const char **data_ptrs, const size_t *data_lens,
                                  const int64_t *base_revs,
                                  const char **src_urls, const int64_t *src_revs,
                                  const char **prop_names, const char **prop_vals,
                                  int dry_run, char **err_out) {
    ShSession *s = (ShSession *)sess_h;
    if (n_ops <= 0) {
        if (err_out) *err_out = sh_dup_cstr("commit_ops called with 0 operations");
        return NULL;
    }

    apr_pool_t *cpool = svn_pool_create(s->pool);
    svn_revnum_t head = 0;
    svn_error_t *e = svn_ra_get_latest_revnum(s->ra, &head, cpool);
    if (e) { *err_out = sh_format_err(e); apr_pool_destroy(cpool); return NULL; }

    const char *repos_root = NULL;
    e = svn_ra_get_repos_root2(s->ra, &repos_root, cpool);
    if (e) { *err_out = sh_format_err(e); apr_pool_destroy(cpool); return NULL; }

    std::map<std::string, DirNode *> all_dirs;
    std::vector<DirNode *> dir_arena;
    std::map<std::string, int> dir_item_map; // rel -> explicit kind target mapping

    auto get_dir = [&](const std::string &drel, auto &&self) -> DirNode * {
        auto it = all_dirs.find(drel);
        if (it != all_dirs.end()) return it->second;
        DirNode *dn = new DirNode();
        dn->rel = drel;
        dn->pool = svn_pool_create(cpool);
        all_dirs[drel] = dn;
        dir_arena.push_back(dn);
        if (!drel.empty()) {
            DirNode *parent = self(parent_of(drel), self);
            parent->children[drel] = dn;
        }
        return dn;
    };

    DirNode *root_dir = get_dir("", get_dir);

    std::vector<CommitItem> items;
    items.reserve(n_ops);

    const char *sess_url_c = NULL;
    svn_ra_get_session_url(s->ra, &sess_url_c, cpool);
    std::string sess_url = sess_url_c ? sess_url_c : "";
    while (!sess_url.empty() && sess_url.back() == '/') sess_url.pop_back();

    auto to_session_rel = [&](const std::string &in_raw) -> std::string {
        std::string raw = in_raw;
        std::string full_url;
        if (raw.find("://") != std::string::npos) {
            full_url = raw;
        } else if (!raw.empty() && raw[0] == '/') {
            full_url = std::string(repos_root) + raw;
        } else {
            while (!raw.empty() && raw.front() == '/') raw.erase(raw.begin());
            full_url = sess_url + "/" + raw;
        }
        while (!full_url.empty() && full_url.back() == '/') full_url.pop_back();
        if (full_url == sess_url) return "";
        const char *sr = svn_uri_skip_ancestor(sess_url.c_str(), full_url.c_str(), cpool);
        if (sr && sr[0] != '\0') {
            std::string r = sr;
            while (!r.empty() && r.front() == '/') r.erase(r.begin());
            return r;
        }
        // If path is outside session URL, we cannot address it via this session's editor cleanly -> return special marker
        return std::string("\x01OUTSIDE\x01") + full_url;
    };

    for (int i = 0; i < n_ops; i++) {
        std::string rel = to_session_rel(paths[i] ? paths[i] : "");
        if (rel.compare(0, 10, "\x01OUTSIDE\x01") == 0) {
            if (err_out) *err_out = sh_dup_cstr(("Path '" + std::string(paths[i]) + "' is outside commit session URL '" + sess_url + "'; pass base_url covering all ops").c_str());
            for (DirNode *d : dir_arena) delete d;
            apr_pool_destroy(cpool);
            return NULL;
        }

        CommitItem it;
        it.kind = op_kinds[i];
        it.rel = rel;
        it.data = data_ptrs ? data_ptrs[i] : NULL;
        it.len = data_lens ? data_lens[i] : 0;
        it.base_rev = base_revs ? base_revs[i] : -1;
        if (src_urls && src_urls[i]) {
            std::string su = src_urls[i];
            if (su.find("://") == std::string::npos) {
                if (!su.empty() && su[0] == '/') su = std::string(repos_root) + su;
                else su = sess_url + "/" + su;
            }
            it.src_url = apr_pstrdup(cpool, su.c_str());
        }
        it.src_rev = src_revs ? src_revs[i] : -1;
        if (prop_names && prop_names[i]) {
            it.prop_name = prop_names[i];
            if (prop_vals && prop_vals[i]) {
                it.prop_val = prop_vals[i];
                it.has_prop_val = true;
            }
        }

        if (it.kind == OP_PUT || it.kind == OP_CP || it.kind == OP_FPROPSET || it.kind == OP_FPROPDEL || it.kind == OP_RM) {
            // Ensure all ancestor dirs exist in tree
            get_dir(parent_of(it.rel), get_dir);
            // Also register file_indices on parent if not pure dir RM.
            DirNode *p = get_dir(parent_of(it.rel), get_dir);
            p->file_indices.push_back((int)items.size());
        }

        if (it.kind == OP_MKDIR || it.kind == OP_DPROPSET || it.kind == OP_DPROPDEL || it.kind == OP_CPDIR) {
            DirNode *dn = get_dir(it.rel, get_dir);
            (void)dn;
        }
        items.push_back(it);
    }

    // Pre-stat directories to determine which ones need creation
    std::vector<std::string> dir_keys;
    for (auto &kv : all_dirs) {
        if (!kv.first.empty()) dir_keys.push_back(kv.first);
    }
    std::sort(dir_keys.begin(), dir_keys.end(), [](const std::string &a, const std::string &b) {
        size_t ca = std::count(a.begin(), a.end(), '/');
        size_t cb = std::count(b.begin(), b.end(), '/');
        if (ca != cb) return ca < cb;
        return a < b;
    });

    // Track which dirs exist in transaction (either remote exists or being created)
    std::map<std::string, bool> dir_exists;
    dir_exists[""] = true;
    for (const auto &drel : dir_keys) {
        DirNode *dn = all_dirs[drel];
        std::string prel = parent_of(drel);
        bool parent_ok = dir_exists[prel];
        if (!parent_ok) {
            dn->need_create = true;
            dir_exists[drel] = true; // will exist after we create it in txn
            continue;
        }
        bool found = false;
        svn_dirent_t *dent = NULL;
        e = svn_ra_stat(s->ra, drel.c_str(), SVN_INVALID_REVNUM, &dent, cpool);
        if (e) {
            if (e->apr_err == SVN_ERR_FS_NOT_FOUND || e->apr_err == SVN_ERR_RA_DAV_PATH_NOT_FOUND) {
                svn_error_clear(e);
                found = false;
            } else {
                *err_out = sh_format_err(e);
                for (DirNode *d : dir_arena) delete d;
                apr_pool_destroy(cpool);
                return NULL;
            }
        } else {
            found = (dent != NULL);
        }
        if (found && dent->kind == svn_node_dir) {
            dn->need_create = false;
            dir_exists[drel] = true;
        } else if (found) {
            *err_out = sh_dup_cstr(("Expected directory but found non-directory: " + drel).c_str());
            for (DirNode *d : dir_arena) delete d;
            apr_pool_destroy(cpool);
            return NULL;
        } else {
            dn->need_create = true;
            dir_exists[drel] = true;
        }
    }

    // Remove file_indices for ops whose rel itself is a created directory (RM on directory shouldn't be in file_indices for sub files)
    for (size_t i = 0; i < items.size(); i++) {
        // OP_RM handled separately by parent_of(it.rel), so remove OP_RM from file_indices
        DirNode *p = all_dirs[parent_of(items[i].rel)];
        std::vector<int> &fi = p->file_indices;
        fi.erase(std::remove_if(fi.begin(), fi.end(), [&](int idx) {
            return items[idx].kind == OP_RM;
        }), fi.end());
    }

    // IMPORTANT RA RULE: Once a commit editor is open on a session (especially ra_svn / ra_serf),
    // NEVER call non-editor methods like svn_ra_stat on the SAME session.
    // Prefetch ALL needed remote stats into stat_cache BEFORE opening the commit transaction!
    apr_hash_t *pre_stat_cache = apr_hash_make(cpool);
    std::set<std::string> to_stat;
    for (size_t i = 0; i < items.size(); i++) {
        to_stat.insert(items[i].rel);
    }
    for (const auto &dk : dir_keys) {
        to_stat.insert(dk);
    }
    for (const auto &sp : to_stat) {
        if (sp.empty()) continue;
        bool dummy_found = false;
        svn_dirent_t *dummy_d = NULL;
        svn_error_t *se = remote_stat_cached(s, sp.c_str(), pre_stat_cache, &dummy_found, &dummy_d, cpool);
        if (se) {
            // Surface error AFTER making sure no txn is open (none is open yet)
            *err_out = sh_format_err(se);
            for (DirNode *d : dir_arena) { apr_pool_destroy(d->pool); delete d; }
            apr_pool_destroy(cpool);
            return NULL;
        }
    }
    // Also re-evaluate dir need_create using pre_stat_cache so directory stat results are consistent
    for (auto &kv : all_dirs) {
        DirNode *dn = kv.second;
        if (dn->rel.empty()) continue;
        bool found = false;
        svn_dirent_t *dent = NULL;
        svn_error_t *se = remote_stat_cached(s, dn->rel.c_str(), pre_stat_cache, &found, &dent, cpool);
        if (se) {
            *err_out = sh_format_err(se);
            for (DirNode *d2 : dir_arena) { apr_pool_destroy(d2->pool); delete d2; }
            apr_pool_destroy(cpool);
            return NULL;
        }
        if (found && dent->kind == svn_node_dir) {
            // need_create is also governed by whether parent needed create; computed already above.
            if (!dn->need_create) dn->need_create = false;
        } else {
            dn->need_create = true;
        }
    }

    apr_hash_t *rp = apr_hash_make(cpool);
    if (log_msg) apr_hash_set(rp, SVN_PROP_REVISION_LOG, APR_HASH_KEY_STRING, svn_string_create(log_msg, cpool));

    CommitOut cout;
    const svn_delta_editor_t *ed = NULL;
    void *eb = NULL;
    e = svn_ra_get_commit_editor3(s->ra, &ed, &eb, rp, commit_cb, &cout, NULL, TRUE, cpool);
    if (e) {
        *err_out = sh_format_err(e);
        for (DirNode *d : dir_arena) delete d;
        apr_pool_destroy(cpool);
        return NULL;
    }

    void *root_b = NULL;
    e = ed->open_root(eb, head, cpool, &root_b);
    if (!e) {
        Driver drv = { s, ed, items, all_dirs, NULL, cpool };
        // Build real stat_cache hash
        drv.stat_cache = pre_stat_cache;
        e = drive_dir(&drv, root_dir, NULL, root_b);
    }
    if (!e) {
        e = ed->close_directory(root_b, cpool);
    }

    if (e || dry_run) {
        svn_error_t *ae = ed->abort_edit(eb, cpool);
        if (ae && !e) e = ae;
    } else {
        e = ed->close_edit(eb, cpool);
        if (e) ed->abort_edit(eb, cpool);
    }

    char *result = NULL;
    if (e) {
        if (err_out) *err_out = sh_format_err(e);
    } else {
        std::string js = "{\"committed\":" + std::string(dry_run ? "false" : "true");
        js += ",\"aborted\":" + std::string(dry_run ? "true" : "false");
        js += ",\"dry_run\":" + std::string(dry_run ? "true" : "false");
        js += ",\"base_head\":" + std::to_string((long long)head);
        js += ",\"revision\":" + std::to_string(cout.rev);
        js += ",\"author\":" + sh_json_escape(cout.author);
        js += ",\"date\":" + sh_json_escape(cout.date);
        js += ",\"ops_count\":" + std::to_string(n_ops);
        js += "}";
        result = sh_dup_cstr(js.c_str());
    }

    for (DirNode *d : dir_arena) {
        apr_pool_destroy(d->pool);
        delete d;
    }
    apr_pool_destroy(cpool);
    return result;
}

} // extern "C"
