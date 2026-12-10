#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use poe2_app::{AppError, InstanceLock, start_server};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("poe2_app_test_{label}_{}_{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

async fn raw_http_status(port: u16, request: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0)
}

#[test]
fn portable_single_instance_lock_blocks_second_holder_and_recovers_on_drop() {
    let dir = fresh_temp_dir("lock");
    let lock1 = InstanceLock::acquire(&dir).unwrap();
    assert!(lock1.path().is_file());

    let second = InstanceLock::acquire(&dir);
    assert!(matches!(second, Err(AppError::AlreadyRunning(_))));

    drop(lock1);
    let lock2 = InstanceLock::acquire(&dir).unwrap();
    drop(lock2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn security_middleware_enforces_host_origin_token_cookie_and_asset_allowlist() {
    let dir = fresh_temp_dir("security");
    let server = start_server(dir.clone(), None).await.unwrap();
    let port = server.addr.port();
    let token = server.token.clone();

    // 1. DNS rebinding Host attack -> 403 Forbidden.
    let bad_host = format!(
        "GET /api/status HTTP/1.1\r\nHost: evil.attacker.com:{port}\r\nX-Session-Token: {token}\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(raw_http_status(port, &bad_host).await, 403);

    // 2. Wrong port in Host header -> 403 Forbidden.
    let wrong_port = format!(
        "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:1\r\nX-Session-Token: {token}\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(raw_http_status(port, &wrong_port).await, 403);

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");

    // 3. Missing or wrong X-Session-Token -> 401 Unauthorized.
    let unauth = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    let wrong_tok = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", "0".repeat(64))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok.status().as_u16(), 401);

    // 4. Bad Origin on /api/* -> 403 Forbidden.
    let bad_origin = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &token)
        .header("Origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status().as_u16(), 403);

    // 5. Cross-site Fetch Metadata on /api/* -> 403 Forbidden.
    let cross_site = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &token)
        .header("Sec-Fetch-Site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status().as_u16(), 403);

    // 6. GET / without token -> 403 locked page; GET /?token=... -> 200 + HttpOnly SameSite=Strict cookie;
    //    subsequent GET / with cookie -> 200 (F5 reload works after replaceState!).
    let locked = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(locked.status().as_u16(), 403);

    let authed_index = client
        .get(format!("{base}/?token={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(authed_index.status().as_u16(), 200);
    let set_cookie = authed_index
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(set_cookie.contains("poe2_page_gate="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    // API bearer secret MUST NEVER be stored in any loopback cookie!
    assert!(!set_cookie.contains(&token));

    // Page-gate cookie MUST grant ZERO access to `/api/*`!
    let page_gate_val = set_cookie
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("poe2_page_gate=")
        .unwrap();
    let gate_rejected = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", page_gate_val)
        .send()
        .await
        .unwrap();
    assert_eq!(gate_rejected.status().as_u16(), 401);

    let cookie_pair = set_cookie.split(';').next().unwrap();
    let reload_index = client
        .get(format!("{base}/"))
        .header("Cookie", cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(reload_index.status().as_u16(), 200);

    // 7. Path traversal & disallowed extension blocked on /assets/game/*; valid PNG served cleanly.
    let trav1 = client
        .get(format!("{base}/assets/game/icons/..%2Fpoe2-craft.db"))
        .send()
        .await
        .unwrap();
    assert_ne!(trav1.status().as_u16(), 200);

    let bad_ext = client
        .get(format!("{base}/assets/game/icons/evil.exe"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ext.status().as_u16(), 400);

    let icons_dir = dir.join("assets").join("icons");
    fs::create_dir_all(&icons_dir).unwrap();
    fs::write(icons_dir.join("test_orb_123456.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let good_icon = client
        .get(format!("{base}/assets/game/icons/test_orb_123456.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(good_icon.status().as_u16(), 200);
    assert_eq!(
        good_icon
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "image/png"
    );
    assert_eq!(
        good_icon
            .headers()
            .get("cross-origin-resource-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "same-origin"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn full_http_api_workflow_status_catalog_wallet_clipboard_goals_weights_and_solve() {
    let dir = fresh_temp_dir("workflow");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // Portable SQLite DB created strictly inside temp dir.
    assert!(dir.join("poe2-craft.db").is_file());

    // 1. GET /api/status
    let status: Value = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["source"], "builtin_wand_fallback");
    assert!(status["counts"]["wands"].as_u64().unwrap() >= 5);

    // 2. GET /api/catalog/classes + /api/catalog/items?class=Wand + /api/catalog/wands alias
    let classes: Value = client
        .get(format!("{base}/api/catalog/classes"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        classes
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "Wand" && c["trade_category"] == "weapon.wand")
    );

    let items_wand: Value = client
        .get(format!("{base}/api/catalog/items?class=Wand"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(items_wand["item_class_id"], "Wand");
    assert_eq!(items_wand["trade_category"], "weapon.wand");

    let catalog: Value = client
        .get(format!("{base}/api/catalog/wands"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let families = catalog["families"].as_array().unwrap();
    assert_ne!(families.len(), 0);

    // Verify Lightning +5 and Cold +5 have DISTINCT mod_group (selectable separately)
    // yet share the SAME exclusion_group (mutually exclusive in solver!).
    let lightning_lvl = families
        .iter()
        .find(|f| f["primary_stat_id"] == "lightning_spell_skill_gem_level_+")
        .unwrap();
    let cold_lvl = families
        .iter()
        .find(|f| f["primary_stat_id"] == "cold_spell_skill_gem_level_+")
        .unwrap();
    assert_ne!(lightning_lvl["mod_group"], cold_lvl["mod_group"]);
    assert_eq!(
        lightning_lvl["exclusion_groups"],
        cold_lvl["exclusion_groups"]
    );

    let spell_dmg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap();
    let cast_speed = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap();

    // 3. POST /api/weights/override (set & reset)
    let mod_id = spell_dmg["tiers"][0]["mod_id"].as_str().unwrap();
    let ov: Value = client
        .post(format!("{base}/api/weights/override"))
        .header("X-Session-Token", &token)
        .json(&json!({ "mod_id": mod_id, "base_tag": "wand", "weight": 777.0 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ov["manual_override"], true);
    assert_eq!(ov["weight"], 777.0);

    let reset_ov: Value = client
        .post(format!("{base}/api/weights/override"))
        .header("X-Session-Token", &token)
        .json(&json!({ "mod_id": mod_id, "base_tag": "wand", "weight": null }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset_ov["manual_override"], false);

    // 3b. GET /api/weights/export + POST /api/weights/import (must preserve manual overrides!)
    client
        .post(format!("{base}/api/weights/override"))
        .header("X-Session-Token", &token)
        .json(&json!({ "mod_id": mod_id, "base_tag": "wand", "weight": 888.0 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let exported: Value = client
        .get(format!("{base}/api/weights/export"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exported["version"], 1);
    assert_ne!(exported["entries"].as_array().unwrap().len(), 0);

    let imported_res: Value = client
        .post(format!("{base}/api/weights/import"))
        .header("X-Session-Token", &token)
        .json(&exported)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(imported_res["source"], "community_pack");
    assert!(imported_res["imported"].as_u64().unwrap() > 0);

    // Manual override MUST survive community pack import!
    let cat_after_import: Value = client
        .get(format!("{base}/api/catalog/items?class=Wand"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let spell_tier = cat_after_import["families"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|f| f["tiers"].as_array().unwrap())
        .find(|t| t["mod_id"] == mod_id)
        .unwrap();
    assert_eq!(spell_tier["manual_override"], true);
    assert_eq!(spell_tier["weight"], 888.0);

    // Invalid weight pack with typo mod_id MUST return 400 and preserve existing community weights!
    let bad_pack = json!({
        "version": 1,
        "patch": "0.4.0",
        "source": "community_pack",
        "entries": [
            { "mod_id": "NonExistentTypoModId999", "base_tag": "wand", "weight": 500.0 }
        ]
    });
    let bad_import = client
        .post(format!("{base}/api/weights/import"))
        .header("X-Session-Token", &token)
        .json(&bad_pack)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_import.status().as_u16(), 400);
    let exported_after_bad: Value = client
        .get(format!("{base}/api/weights/export"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        exported_after_bad["entries"].as_array().unwrap().len(),
        exported["entries"].as_array().unwrap().len()
    );

    // Clean up manual override before solver test.
    client
        .post(format!("{base}/api/weights/override"))
        .header("X-Session-Token", &token)
        .json(&json!({ "mod_id": mod_id, "base_tag": "wand", "weight": null }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 4. PUT & GET /api/wallet
    let mut balances = BTreeMap::new();
    balances.insert("divine-orb".to_owned(), 12.0);
    balances.insert("exalted-orb".to_owned(), 250.0);
    client
        .put(format!("{base}/api/wallet"))
        .header("X-Session-Token", &token)
        .json(&json!({ "balances": balances }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let wal: Value = client
        .get(format!("{base}/api/wallet"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wal["balances"]["divine-orb"], 12.0);
    assert_eq!(wal["balances"]["exalted-orb"], 250.0);

    // 5. POST /api/clipboard/parse (valid Rare Wand + blocked Corrupted Wand)
    let sample_wand = "\
Item Class: Wands\r\n\
Rarity: Rare\r\n\
Storm Spire\r\n\
Galvanic Wand\r\n\
--------\r\n\
Item Level: 82\r\n\
--------\r\n\
110% increased Spell Damage\r\n\
+5 to Level of all Lightning Spell Skills (fractured)\r\n\
26% increased Cast Speed\r\n";
    let clip: Value = client
        .post(format!("{base}/api/clipboard/parse"))
        .header("X-Session-Token", &token)
        .json(&json!({ "text": sample_wand }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clip["is_wand"], true);
    assert_eq!(clip["can_use_as_start"], true);
    assert_eq!(clip["matched_affixes"].as_array().unwrap().len(), 3);

    let corrupted_wand = format!("{sample_wand}--------\r\nCorrupted\r\n");
    let clip_bad: Value = client
        .post(format!("{base}/api/clipboard/parse"))
        .header("X-Session-Token", &token)
        .json(&json!({ "text": corrupted_wand }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clip_bad["can_use_as_start"], false);

    // 6. Goals CRUD (/api/goals) — including rapid same-second saves producing distinct IDs.
    let created: Value = client
        .post(format!("{base}/api/goals"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "name": "Endgame Lightning Wand",
            "goal": { "ilvl": 82, "required": [] }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = created["id"].as_str().unwrap().to_owned();

    let created2: Value = client
        .post(format!("{base}/api/goals"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "name": "Starter Wand",
            "goal": { "ilvl": 78, "required": [] }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id2 = created2["id"].as_str().unwrap().to_owned();
    assert_ne!(goal_id, goal_id2);

    let goals: Value = client
        .get(format!("{base}/api/goals"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(goals.as_array().unwrap().iter().any(|g| g["id"] == goal_id));

    let del = client
        .delete(format!("{base}/api/goals/{goal_id}"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status().as_u16(), 204);

    // 7. POST /api/solve (real SSP + RiskAverse + Salvage + Breakdown + MC + Break-Even + Sensitivity)
    let solve_body = json!({
        "item_class": "Wand",
        "allowed_base_ids": [catalog["bases"][5]["base_id"]],
        "ilvl": 82,
        "required": [
            { "mod_group": spell_dmg["mod_group"], "min_tier": 1, "max_tier": 2, "min_roll_value": 100 },
            { "mod_group": cast_speed["mod_group"], "min_tier": 1, "max_tier": 2, "min_roll_value": null }
        ],
        "groups": [],
        "budget": 20.0,
        "budget_unit": "div",
        "salvage_good_miss_ex": 15.0,
        "mc_rollouts": 1000,
        "max_states": 3000
    });
    let solved: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&solve_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(solved["item_class_id"], "Wand");
    let strategies = solved["report"]["strategies"].as_array().unwrap();
    assert!(strategies.iter().any(|s| s["kind"] == "RiskAverse"));
    assert!(solved["report"]["explored_states"].as_u64().unwrap() >= 4);
    assert!(solved["report"]["evaluated_actions"].as_u64().unwrap() > 0);
    assert!(solved["report"]["evaluated_outcomes"].as_u64().unwrap() > 0);
    assert_eq!(solved["report"]["mc_rollouts"].as_u64().unwrap(), 1000);
    assert!(solved["report"]["solve_ms"].as_u64().is_some());
    assert!(
        solved["report"]["strategies"][0]["expected_cost"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    assert_eq!(solved["neural_stats"], solved["report"]["neural_stats"]);
    assert!(solved["neural_stats"]["enabled"].is_boolean());
    assert!(solved["neural_stats"]["model_version"].is_u64());

    // 7b. Explicit use_neural_guide=false disables CraftNet guidance while returning valid solve.
    let mut solve_no_neural = solve_body.clone();
    solve_no_neural["use_neural_guide"] = json!(false);
    let solved_off: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&solve_no_neural)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(solved_off["neural_stats"]["enabled"], json!(false));
    assert_eq!(solved_off["neural_stats"]["states_scored"], json!(0));
    assert_eq!(
        solved_off["neural_stats"],
        solved_off["report"]["neural_stats"]
    );

    // 8. Impossible fixed-roll min_roll_value (e.g. >= 6 on fixed +5 Lightning) -> 422 localized Russian error.
    let impossible_resp = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "allowed_base_ids": [catalog["bases"][5]["base_id"]],
            "ilvl": 82,
            "required": [
                { "mod_group": lightning_lvl["mod_group"], "min_tier": 1, "max_tier": 1, "min_roll_value": 6 }
            ],
            "groups": [],
            "budget": 50.0,
            "budget_unit": "div",
            "mc_rollouts": 500,
            "max_states": 1000
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(impossible_resp.status().as_u16(), 422);
    let err_json: Value = impossible_resp.json().await.unwrap();
    let err_msg = err_json["error"].as_str().unwrap();
    assert!(
        !err_msg.contains("solver error:"),
        "raw English solver error leaked: {err_msg}"
    );
    // Also verify AppError::Solver variants format cleanly in Russian without raw English prefix.
    let unreach_msg = AppError::Solver(poe2_solver::SolverError::GoalUnreachable).to_string();
    assert!(
        !unreach_msg.contains("solver error:") && unreach_msg.contains("Не удалось"),
        "expected Russian SolverError::GoalUnreachable, got: {unreach_msg}"
    );

    // 9. Multi-base order independence: [Attuned, Galvanic] vs [Galvanic, Attuned] -> same best_base_id.
    let base_attuned = catalog["bases"][2]["base_id"].as_u64().unwrap();
    let base_galvanic = catalog["bases"][5]["base_id"].as_u64().unwrap();
    let solve_order_a: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "allowed_base_ids": [base_attuned, base_galvanic],
            "ilvl": 82,
            "required": [
                { "mod_group": lightning_lvl["mod_group"], "min_tier": 1, "max_tier": 1, "min_roll_value": null }
            ],
            "groups": [],
            "budget": 20.0,
            "budget_unit": "div",
            "mc_rollouts": 500,
            "max_states": 1500
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let solve_order_b: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "allowed_base_ids": [base_galvanic, base_attuned],
            "ilvl": 82,
            "required": [
                { "mod_group": lightning_lvl["mod_group"], "min_tier": 1, "max_tier": 1, "min_roll_value": null }
            ],
            "groups": [],
            "budget": 20.0,
            "budget_unit": "div",
            "mc_rollouts": 500,
            "max_states": 1500
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(solve_order_a["best_base_id"], solve_order_b["best_base_id"]);
    assert_eq!(solve_order_a["best_base_id"], base_galvanic);

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ui_assets_route_status_allowlist_and_market_startup_sync_policy() {
    let dir = fresh_temp_dir("ui_and_sync");
    let ui_dir = dir.join("assets").join("ui");
    fs::create_dir_all(&ui_dir).unwrap();
    fs::write(ui_dir.join("rare_header_left.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    // Unregistered PNG must NOT be surfaced in status.ui_assets!
    fs::write(ui_dir.join("unknown_extra.png"), b"\x89PNG\r\n\x1a\n").unwrap();

    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // 1. /api/status exposes curated ui_assets + background activity flags.
    let status: Value = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["dump_in_progress"], false);
    assert_eq!(status["market_sync_in_progress"], false);
    assert_eq!(status["counts"]["ui_textures"], 1);
    assert_eq!(
        status["ui_assets"]["rare_header_left"],
        "rare_header_left.png"
    );
    assert!(status["ui_assets"].get("unknown_extra").is_none());

    // 2. /assets/game/ui/{name} serves PNG with no-cache + CORP and blocks traversal/non-PNG.
    let bad_ui = client
        .get(format!("{base}/assets/game/ui/..%2Fpoe2-craft.db"))
        .send()
        .await
        .unwrap();
    assert_ne!(bad_ui.status().as_u16(), 200);

    let bad_ui_ext = client
        .get(format!("{base}/assets/game/ui/rare_header_left.svg"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ui_ext.status().as_u16(), 400);

    let good_ui = client
        .get(format!("{base}/assets/game/ui/rare_header_left.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(good_ui.status().as_u16(), 200);
    assert_eq!(
        good_ui
            .headers()
            .get("cache-control")
            .unwrap()
            .to_str()
            .unwrap(),
        "no-cache"
    );
    assert_eq!(
        good_ui
            .headers()
            .get("cross-origin-resource-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "same-origin"
    );

    // 3. Startup market sync policy: BuiltinFallback needs sync; fresh non-empty PoeNinja does not;
    //    stale (>30min) or empty-items Poe2Scout needs sync.
    assert_eq!(
        server.state.market_needs_startup_sync().as_deref(),
        Some("Standard")
    );

    let now_u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut fresh_items = BTreeMap::new();
    fresh_items.insert(
        "divine-orb".to_owned(),
        poe2_market::CurrencyPriceEntry {
            id: "divine-orb".to_owned(),
            name: "Divine Orb".to_owned(),
            category: "Currency".to_owned(),
            exalted_value: 1112.0,
            divine_value: 1.0,
            volume: 5000.0,
        },
    );
    {
        let mut guard = server.state.market_prices.write().unwrap();
        *guard = poe2_market::MarketPrices {
            league: "Fate of the Vaal".to_owned(),
            fetched_unix_secs: now_u64,
            source: poe2_market::PriceSource::PoeNinja,
            divine_to_exalted: 1112.0,
            items: fresh_items.clone(),
        };
    }
    assert_eq!(server.state.market_needs_startup_sync(), None);

    {
        let mut guard = server.state.market_prices.write().unwrap();
        guard.fetched_unix_secs = now_u64.saturating_sub(31 * 60);
    }
    assert_eq!(
        server.state.market_needs_startup_sync().as_deref(),
        Some("Fate of the Vaal")
    );

    {
        let mut guard = server.state.market_prices.write().unwrap();
        guard.fetched_unix_secs = now_u64;
        guard.source = poe2_market::PriceSource::Poe2Scout;
        guard.items.clear();
    }
    assert_eq!(
        server.state.market_needs_startup_sync().as_deref(),
        Some("Fate of the Vaal")
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn hotkey_settings_api_validates_persists_and_handles_two_phase_tray_rebind() {
    let dir = fresh_temp_dir("hotkey_api");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // 1. Default GET /api/settings/hotkey returns Alt+C + safe presets.
    let initial: Value = client
        .get(format!("{base}/api/settings/hotkey"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["hotkey"], "Alt+C");
    let presets = initial["supported_presets"].as_array().unwrap();
    assert!(presets.iter().any(|p| p == "Alt+C"));
    assert!(presets.iter().any(|p| p == "Ctrl+Shift+C"));
    assert!(presets.iter().any(|p| p == "F8"));

    // 2. Reject bare printable keys and dangerous/clipboard shortcuts with 400 + Russian message.
    for bad in ["C", "Ctrl+C", "Alt+F4", "F12", "Ctrl+Alt+Delete", "Shift+S"] {
        let resp = client
            .put(format!("{base}/api/settings/hotkey"))
            .header("X-Session-Token", &token)
            .json(&json!({ "hotkey": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            400,
            "expected 400 Bad Request for `{bad}`"
        );
        let body: Value = resp.json().await.unwrap();
        assert!(
            !body["error"].as_str().unwrap_or("").is_empty(),
            "expected error text for `{bad}`"
        );
    }

    // 3. Valid PUT canonicalizes hotkey, persists to SQLite, and updates /api/status.
    let updated: Value = client
        .put(format!("{base}/api/settings/hotkey"))
        .header("X-Session-Token", &token)
        .json(&json!({ "hotkey": "shift + ctrl + c" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["hotkey"], "Ctrl+Shift+C");

    let status: Value = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["hotkey"], "Ctrl+Shift+C");

    server.state.request_shutdown();
    let _ = server.join_handle.await;

    // 4. Reload against same SQLite data_dir with tray_enabled=true: persists "Ctrl+Shift+C",
    //    returns 503 while TrayPending, then handles live two-phase rebind & 409 conflict cleanly.
    let reloaded = poe2_app::start_server_with_tray(dir.clone(), None, true)
        .await
        .unwrap();
    let base2 = format!("http://127.0.0.1:{}", reloaded.addr.port());
    let token2 = reloaded.token.clone();

    let after_reload: Value = client
        .get(format!("{base2}/api/settings/hotkey"))
        .header("X-Session-Token", &token2)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_reload["hotkey"], "Ctrl+Shift+C");

    let pending_resp = client
        .put(format!("{base2}/api/settings/hotkey"))
        .header("X-Session-Token", &token2)
        .json(&json!({ "hotkey": "F9" }))
        .send()
        .await
        .unwrap();
    assert_eq!(pending_resp.status().as_u16(), 503);

    // Attach simulated tray thread that rejects "Alt+S" as AlreadyTaken and accepts "F9".
    let (tx, rx) = std::sync::mpsc::channel::<poe2_app::hotkey::HotkeyCommand>();
    reloaded.state.attach_tray_hotkey_bridge(
        poe2_app::hotkey::HotkeyBridge::new(tx, None),
        true,
        None,
    );
    let tray_sim = std::thread::spawn(move || {
        let mut active_id = 0x2042;
        let mut committed = Vec::new();
        while let Ok(cmd) = rx.recv() {
            match cmd {
                poe2_app::hotkey::HotkeyCommand::Prepare { spec, reply } => {
                    if spec.canonical() == "Alt+S" {
                        let _ = reply.send(Err(poe2_app::hotkey::HotkeyBindError::AlreadyTaken));
                    } else {
                        let next_id = if active_id == 0x2042 { 0x2043 } else { 0x2042 };
                        let _ =
                            reply.send(Ok(poe2_app::hotkey::PrepareOutcome::Registered(next_id)));
                    }
                }
                poe2_app::hotkey::HotkeyCommand::Commit {
                    new_id,
                    spec,
                    reply,
                } => {
                    active_id = new_id;
                    committed.push((new_id, spec.canonical().to_owned()));
                    let _ = reply.send(());
                }
                poe2_app::hotkey::HotkeyCommand::Abort { reply, .. } => {
                    let _ = reply.send(());
                }
            }
        }
        committed
    });

    // Conflict -> 409 with Russian message; old hotkey "Ctrl+Shift+C" remains intact.
    let conflict = client
        .put(format!("{base2}/api/settings/hotkey"))
        .header("X-Session-Token", &token2)
        .json(&json!({ "hotkey": "Alt+S" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status().as_u16(), 409);
    let conflict_body: Value = conflict.json().await.unwrap();
    assert!(
        conflict_body["error"]
            .as_str()
            .unwrap_or("")
            .contains("уже занята"),
        "expected localized conflict error, got {conflict_body}"
    );

    // Successful live rebind to F9 -> 200 OK, active=true, committed on tray thread.
    let rebound: Value = client
        .put(format!("{base2}/api/settings/hotkey"))
        .header("X-Session-Token", &token2)
        .json(&json!({ "hotkey": "f9" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rebound["hotkey"], "F9");
    assert_eq!(rebound["active"], true);
    assert!(rebound["error"].is_null());

    reloaded.state.detach_tray_hotkey_bridge();
    let committed = tray_sim.join().unwrap();
    assert_eq!(committed, vec![(0x2043, "F9".to_owned())]);

    // 5. Simulate tray stopping right after Prepare (before Commit): SQLite persists "F10",
    //    and PUT MUST NOT falsely claim `active: true`!
    let (tx_drop, rx_drop) = std::sync::mpsc::channel::<poe2_app::hotkey::HotkeyCommand>();
    reloaded.state.attach_tray_hotkey_bridge(
        poe2_app::hotkey::HotkeyBridge::new(tx_drop, None),
        true,
        None,
    );
    let tray_dropper = std::thread::spawn(move || {
        if let Ok(poe2_app::hotkey::HotkeyCommand::Prepare { reply, .. }) = rx_drop.recv() {
            let _ = reply.send(Ok(poe2_app::hotkey::PrepareOutcome::Registered(0x2042)));
        }
        // Drop `rx_drop` before receiving `Commit`, simulating tray shutdown during SQLite write.
    });
    let unconfirmed: Value = client
        .put(format!("{base2}/api/settings/hotkey"))
        .header("X-Session-Token", &token2)
        .json(&json!({ "hotkey": "F10" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    tray_dropper.join().unwrap();
    assert_eq!(unconfirmed["hotkey"], "F10");
    assert_eq!(unconfirmed["active"], false);
    assert!(
        unconfirmed["error"]
            .as_str()
            .unwrap_or("")
            .contains("остановился"),
        "expected unconfirmed commit error, got {unconfirmed}"
    );

    reloaded.state.request_shutdown();
    let _ = reloaded.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ux_solver_upgrade_auto_base_ilvl_hidden_hub_roll_bounds_and_copilot_wizard() {
    let dir = fresh_temp_dir("ux_copilot");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // 1. Catalog tiers MUST carry exact per-tier roll bounds & primary stat RU/EN labels.
    let catalog: Value = client
        .get(format!("{base}/api/catalog/wands"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_dmg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap();
    let cast_speed = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap();
    let lightning_lvl = families
        .iter()
        .find(|f| f["primary_stat_id"] == "lightning_spell_skill_gem_level_+")
        .unwrap();
    let mana_fam = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_maximum_mana")
        .unwrap();
    let crit_fam = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_critical_strike_chance_+%")
        .unwrap();

    for t in spell_dmg["tiers"].as_array().unwrap() {
        let lo = t["primary_roll_min"].as_i64().unwrap();
        let hi = t["primary_roll_max"].as_i64().unwrap();
        assert!(lo <= hi && hi > 0);
        assert_ne!(t["primary_stat_label_ru"].as_str().unwrap(), "");
        assert_ne!(t["primary_stat_label_en"].as_str().unwrap(), "");
    }

    // 2. Auto-base ("Любая база" = empty allowed_base_ids) + Auto-ilvl + check_trade_bases=false:
    //    - Must pick Galvanic Wand for Lightning goal
    //    - Step 1 MUST be concrete (NO `enter_market` dummy step!)
    //    - Zero synthetic 12/6 Div offers; symbolic break-even present with `is_symbolic: true`
    let solve_req = json!({
        "item_class": "Wand",
        "allowed_base_ids": [],
        "ilvl": 82,
        "required": [
            { "mod_group": lightning_lvl["mod_group"], "min_tier": 1, "max_tier": 1, "min_roll_value": null },
            { "mod_group": cast_speed["mod_group"], "min_tier": 1, "max_tier": 2, "min_roll_value": null }
        ],
        "groups": [],
        "budget": 30.0,
        "budget_unit": "div",
        "auto_base": true,
        "auto_ilvl": true,
        "check_trade_bases": false,
        "mc_rollouts": 500,
        "max_states": 2500
    });
    let solved: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&solve_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(solved["best_base_name_en"], "Galvanic Wand");
    assert!(solved["considered_bases_count"].as_u64().unwrap() >= 5);
    assert!(solved["auto_ilvl_chosen"].as_u64().unwrap() >= 81);
    assert_ne!(solved["selection_explanation_ru"].as_str().unwrap(), "");
    assert_ne!(solved["selection_explanation_en"].as_str().unwrap(), "");
    assert_eq!(solved["trade_market_checks"].as_array().unwrap().len(), 0);

    let plan_steps = solved["report"]["strategies"][0]["plan_steps"]
        .as_array()
        .unwrap();
    assert_ne!(plan_steps.len(), 0);
    assert!(
        !plan_steps.iter().any(|s| s["action_id"] == "enter_market"),
        "enter_market dummy step must be hidden from plan_steps"
    );
    assert_eq!(plan_steps[0]["action_id"], "buy_white_base");
    assert_eq!(plan_steps[0]["entry_offer_id"], "white_base");

    let break_evens = solved["report"]["entry_break_evens"].as_array().unwrap();
    assert_ne!(break_evens.len(), 0);
    assert!(break_evens.iter().all(|b| b["is_symbolic"] == true));

    // 3. POST /api/copilot/step:
    //    (a) 0-mod Normal white base -> concrete action (Transmute/Alchemy) + clickable next_item!
    let galvanic_id = solved["best_base_id"].as_u64().unwrap();
    let copilot_goal = json!({
        "item_class": "Wand",
        "allowed_base_ids": [galvanic_id],
        "ilvl": 82,
        "required": [
            { "mod_group": spell_dmg["mod_group"], "min_tier": 1, "max_tier": 2, "min_roll_value": null },
            { "mod_group": cast_speed["mod_group"], "min_tier": 1, "max_tier": 2, "min_roll_value": null }
        ],
        "groups": [],
        "budget": 20.0,
        "budget_unit": "div",
        "auto_base": false,
        "auto_ilvl": false,
        "check_trade_bases": false,
        "mc_rollouts": 500,
        "max_states": 2000
    });

    let step_normal: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": copilot_goal,
            "live_item": {
                "rarity": "Normal",
                "base_id": galvanic_id,
                "ilvl": 82,
                "affixes": [],
                "corrupted": false,
                "mirrored": false
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step_normal["done"], false);
    assert!(step_normal["action_id"].as_str().is_some());
    assert!(step_normal["remaining_expected_cost_ex"].as_f64().unwrap() > 0.0);
    assert!(step_normal["remaining_expected_steps"].as_f64().unwrap() >= 1.0);
    let outcomes = step_normal["clickable_outcomes"].as_array().unwrap();
    assert_ne!(outcomes.len(), 0);

    //    (b) Click the first non-goal outcome to advance cleanly from Normal -> Magic/Rare!
    let clicked_next = outcomes
        .iter()
        .find(|o| o["is_goal"] == false && o["next_item"].is_object())
        .unwrap()["next_item"]
        .clone();
    let step_next: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": copilot_goal,
            "live_item": clicked_next
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step_next["done"], false);
    assert!(step_next["action_id"].as_str().is_some());

    //    (c) Rare item with 1 of 2 required mods + 3 Well of Souls Desecration choices:
    //        choice #2 completes the goal -> MUST be ranked #1 with recommended=true, cost=0.0!
    let step_desec: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": copilot_goal,
            "live_item": {
                "rarity": "Rare",
                "base_id": galvanic_id,
                "ilvl": 82,
                "affixes": [
                    { "mod_group": spell_dmg["mod_group"], "tier": 1, "roll_class": 0, "provenance": "Normal" }
                ],
                "corrupted": false,
                "mirrored": false
            },
            "desecration_choices": [
                { "mod_group": mana_fam["mod_group"], "tier": 1 },
                { "mod_group": cast_speed["mod_group"], "tier": 1 },
                { "mod_group": crit_fam["mod_group"], "tier": 1 }
            ]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rankings = step_desec["desecration_rankings"].as_array().unwrap();
    assert_eq!(rankings.len(), 3);
    assert_eq!(rankings[0]["mod_group"], cast_speed["mod_group"]);
    assert_eq!(rankings[0]["recommended"], true);
    assert_eq!(rankings[0]["is_goal"], true);
    assert_eq!(rankings[0]["remaining_expected_cost_ex"], 0.0);
    assert_eq!(rankings[1]["recommended"], false);
    assert_eq!(rankings[2]["recommended"], false);

    //    (d) Advancing with the winning Desecration pick reaches Goal -> done=true!
    let step_done: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": copilot_goal,
            "live_item": rankings[0]["next_item"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step_done["done"], true);
    assert_eq!(step_done["message_ru"], "Цель достигнута!");

    //    (e) Invalid Desecration choice on a Normal item MUST NOT be recommended or clickable!
    let step_invalid_desec: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": copilot_goal,
            "live_item": {
                "rarity": "Normal",
                "base_id": galvanic_id,
                "ilvl": 82,
                "affixes": [],
                "corrupted": false,
                "mirrored": false
            },
            "desecration_choices": [
                { "mod_group": cast_speed["mod_group"], "tier": 1 }
            ]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bad_rankings = step_invalid_desec["desecration_rankings"]
        .as_array()
        .unwrap();
    assert_eq!(bad_rankings.len(), 1);
    assert_eq!(bad_rankings[0]["recommended"], false);
    assert!(bad_rankings[0]["remaining_expected_cost_ex"].is_null());
    assert!(bad_rankings[0]["next_item"].is_null());

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn session_and_craft_history_endpoints_support_f5_resume_conflict_and_delete() {
    let dir = fresh_temp_dir("session_history_api");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://{}", server.addr);
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // 1. Fresh DB has no workspace session yet.
    let empty: Value = client
        .get(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["exists"], false);
    assert_eq!(empty["revision"], 0);

    // 2. Save workspace session (rev 0 -> 1); stale rev 0 returns 409 with latest server state.
    let saved1: Value = client
        .put(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "expected_revision": 0,
            "active_history_id": null,
            "state": { "activeTab": "craft", "modLang": "ru", "selectedClassId": "Wand" }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved1["exists"], true);
    assert_eq!(saved1["revision"], 1);

    let conflict_resp = client
        .put(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "expected_revision": 0,
            "active_history_id": null,
            "state": { "activeTab": "stale" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status().as_u16(), 409);
    let conflict_body: Value = conflict_resp.json().await.unwrap();
    assert_eq!(conflict_body["latest"]["revision"], 1);

    // 3. Create craft history entry atomically with workspace state (rev 1 -> 2).
    let created: Value = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "title": "Увядший жезл · ilvl 81",
            "item_class": "Wand",
            "base_name_ru": "Увядший жезл",
            "base_name_en": "Withered Wand",
            "ilvl": 81,
            "rule_profile": "Patch05",
            "status": "planned",
            "expected_cost_ex": 1200.0,
            "expected_cost_div": 1.0,
            "spent_ex": 0.0,
            "steps_completed": 0,
            "snapshot_id": 1,
            "catalog_sig": "wand-sig-1",
            "plan": { "solve_request": { "ilvl": 81 }, "solve_response": { "ok": true } },
            "progress": { "phase": "buy_base", "stepCount": 0, "spentEx": 0 },
            "workspace": {
                "expected_revision": 1,
                "state": { "activeTab": "craft", "selectedClassId": "Wand" }
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let hid = created["summary"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["workspace_revision"], 2);
    assert_eq!(created["active_history_id"], hid);

    // 4. Advance wizard progress via PATCH (rev 2 -> 3) and verify GET /api/session joins active_history.
    let patched: Value = client
        .patch(format!("{base}/api/history/{hid}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 68.5,
            "steps_completed": 3,
            "progress": { "phase": "crafting", "stepCount": 3, "spentEx": 68.5 },
            "workspace": {
                "expected_revision": 2,
                "state": { "activeTab": "craft", "selectedClassId": "Wand", "resultsTab": "wizard" }
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["summary"]["status"], "in_progress");
    assert_eq!(patched["summary"]["steps_completed"], 3);
    assert_eq!(patched["workspace_revision"], 3);

    // Simulate F5 / restart: GET /api/session restores BOTH workspace state and active_history in 1 call!
    let reloaded: Value = client
        .get(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reloaded["revision"], 3);
    assert_eq!(reloaded["state"]["resultsTab"], "wizard");
    assert_eq!(reloaded["active_history"]["id"], hid);
    assert_eq!(reloaded["active_history"]["progress"]["stepCount"], 3);

    // List endpoint returns lightweight summary (no plan/progress blobs).
    let list: Value = client
        .get(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(list[0].get("plan").is_none());

    // 5. Deleting active history clears active_history_id (rev 3 -> 4), and late PATCH gets 404.
    let del_res: Value = client
        .delete(format!("{base}/api/history/{hid}"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_res["deleted"], true);
    assert_eq!(del_res["workspace_revision"], 4);
    assert!(del_res["active_history_id"].is_null());

    let late_patch = client
        .patch(format!("{base}/api/history/{hid}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "completed",
            "spent_ex": 100.0,
            "steps_completed": 4,
            "progress": { "phase": "done" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(late_patch.status().as_u16(), 404);

    // 6. Causal op_id / parent_op_id + per-history progress_revision:
    //    (a) PUT followed by queued PATCH never drops the PATCH (independent op chains).
    //    (b) PATCH without workspace enforces expected_progress_revision (stale Tab A -> 409).
    //    (c) Same-op duplicate (op_id already in applied_client_ops) returns idempotent 200 OK.
    //    (d) Causal chain (step2.parent_op_id == step1.op_id with stale expected_revision) succeeds,
    //        while another tab (missing/different parent_op_id & stale revision) gets strict 409.
    let created2: Value = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "title": "F5 Causal Wand",
            "item_class": "Wand",
            "base_name_ru": "Жезл",
            "base_name_en": "Wand",
            "ilvl": 82,
            "rule_profile": "Patch05",
            "status": "planned",
            "expected_cost_ex": 500.0,
            "expected_cost_div": 4.0,
            "spent_ex": 0.0,
            "steps_completed": 0,
            "snapshot_id": 1,
            "catalog_sig": "wand-sig-1",
            "plan": { "solve_request": { "ilvl": 82 }, "solve_response": { "ok": true } },
            "progress": { "phase": "crafting", "stepCount": 0, "spentEx": 0 },
            "workspace": {
                "expected_revision": 4,
                "state": { "activeTab": "craft", "step": 0 },
                "op_id": "ws-create-2"
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let hid2 = created2["summary"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created2["workspace_revision"], 5);
    assert_eq!(created2["progress_revision"], 1);
    assert_eq!(created2["summary"]["progress_revision"], 1);

    // Verify GET /api/history and GET /api/history/{id} expose progress_revision=1.
    let hist_list2: Value = client
        .get(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist_list2[0]["progress_revision"], 1);
    let hist_one2: Value = client
        .get(format!("{base}/api/history/{hid2}"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist_one2["progress_revision"], 1);

    // (a) Independent workspace PUT (rev 5 -> 6, op ws-switch-tab) followed by detached queued
    //     PATCH for hid2 (no workspace, expected_progress_revision=1) MUST NOT drop the PATCH!
    let ws_put_res: Value = client
        .put(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "expected_revision": 5,
            "active_history_id": hid2,
            "state": { "activeTab": "trade", "step": 0 },
            "op_id": "ws-switch-tab",
            "parent_op_id": "ws-create-2"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ws_put_res["revision"], 6);

    let step1_detached: Value = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 15.0,
            "steps_completed": 1,
            "progress": { "phase": "crafting", "stepCount": 1, "spentEx": 15.0 },
            "expected_progress_revision": 1,
            "progress_op_id": "prog-step-1"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step1_detached["progress_revision"], 2);
    assert_eq!(step1_detached["summary"]["steps_completed"], 1);
    assert!(step1_detached["workspace_revision"].is_null());

    // (b) PATCH without workspace enforces expected_progress_revision: stale Tab A (rev 1) -> 409!
    let stale_detached = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 999.0,
            "steps_completed": 9,
            "progress": { "phase": "crafting", "stepCount": 9 },
            "expected_progress_revision": 1,
            "progress_op_id": "prog-tab-a-stale"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_detached.status().as_u16(), 409);
    let stale_detached_body: Value = stale_detached.json().await.unwrap();
    assert_eq!(stale_detached_body["current_progress_revision"], 2);

    // (c) Same-op duplicate (prog-step-1 already in applied_client_ops) -> idempotent 200 OK!
    let replay_dup_prog: Value = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 777.0,
            "steps_completed": 77,
            "progress": { "phase": "crafting", "stepCount": 77 },
            "expected_progress_revision": 1,
            "progress_op_id": "prog-step-1"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay_dup_prog["progress_revision"], 2);
    assert_eq!(replay_dup_prog["summary"]["steps_completed"], 1);

    // (d) Causal chain: step2 arrives with stale expected_progress_revision=1 & stale
    //     workspace expected_revision=5, but parent_progress_op_id == prog-step-1 and
    //     workspace.parent_op_id == ws-switch-tab -> advances cleanly to prog_rev=3, ws_rev=7!
    let step2_res: Value = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 32.0,
            "steps_completed": 2,
            "progress": { "phase": "crafting", "stepCount": 2, "spentEx": 32.0 },
            "expected_progress_revision": 1,
            "progress_op_id": "prog-step-2",
            "parent_progress_op_id": "prog-step-1",
            "workspace": {
                "expected_revision": 5,
                "state": { "activeTab": "craft", "step": 2 },
                "op_id": "ws-step-2",
                "parent_op_id": "ws-switch-tab"
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step2_res["progress_revision"], 3);
    assert_eq!(step2_res["workspace_revision"], 7);
    assert_eq!(step2_res["summary"]["steps_completed"], 2);

    // Duplicate replay of bundled step2 returns idempotent 200 OK without bumping revisions.
    let step2_dup: Value = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 32.0,
            "steps_completed": 2,
            "progress": { "phase": "crafting", "stepCount": 2, "spentEx": 32.0 },
            "expected_progress_revision": 1,
            "progress_op_id": "prog-step-2",
            "parent_progress_op_id": "prog-step-1",
            "workspace": {
                "expected_revision": 5,
                "state": { "activeTab": "craft", "step": 2 },
                "op_id": "ws-step-2",
                "parent_op_id": "ws-switch-tab"
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(step2_dup["progress_revision"], 3);
    assert_eq!(step2_dup["workspace_revision"], 7);

    // Another tab with missing/different parent_op_id & stale revisions gets strict 409 Conflict!
    let cross_tab_put = client
        .put(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "expected_revision": 5,
            "active_history_id": hid2,
            "state": { "activeTab": "trade" },
            "op_id": "ws-tab-beta-1",
            "parent_op_id": "ws-unrelated-parent"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_tab_put.status().as_u16(), 409);

    let cross_tab_patch = client
        .patch(format!("{base}/api/history/{hid2}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 50.0,
            "steps_completed": 3,
            "progress": { "phase": "crafting", "stepCount": 3 },
            "expected_progress_revision": 2,
            "progress_op_id": "prog-tab-beta-1",
            "parent_progress_op_id": "prog-unrelated-parent",
            "workspace": {
                "expected_revision": 6,
                "state": { "activeTab": "craft", "step": 3 },
                "op_id": "ws-tab-beta-2",
                "parent_op_id": "ws-unrelated-parent"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_tab_patch.status().as_u16(), 409);

    // Verify GET /api/session still has step 2 intact at revision 7 and progress_revision 3!
    let final_session: Value = client
        .get(format!("{base}/api/session"))
        .header("X-Session-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(final_session["revision"], 7);
    assert_eq!(final_session["state"]["step"], 2);
    assert_eq!(final_session["active_history"]["progress_revision"], 3);
    assert_eq!(final_session["active_history"]["progress"]["stepCount"], 2);

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn client_supplied_history_id_idempotent_create_replay_and_patch() {
    let dir = fresh_temp_dir("history_client_id");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://{}", server.addr);
    let token = server.token.clone();
    let client = reqwest::Client::new();

    let make_create_body = |id: &str, op_id: &str, ws_expected: i64, ws_op: &str| {
        json!({
            "id": id,
            "op_id": op_id,
            "title": "Client-ID Wand",
            "item_class": "Wand",
            "base_name_ru": "Жезл",
            "base_name_en": "Wand",
            "ilvl": 82,
            "rule_profile": "Patch05",
            "status": "planned",
            "expected_cost_ex": 250.0,
            "expected_cost_div": 2.0,
            "spent_ex": 0.0,
            "steps_completed": 0,
            "snapshot_id": 1,
            "catalog_sig": "wand-sig-1",
            "plan": { "solve_request": { "ilvl": 82 }, "solve_response": { "ok": true } },
            "progress": { "phase": "crafting", "stepCount": 0, "spentEx": 0 },
            "workspace": {
                "expected_revision": ws_expected,
                "state": { "activeTab": "craft", "step": 0 },
                "op_id": ws_op
            }
        })
    };

    // 1. Invalid client-supplied IDs MUST be rejected with 400 Bad Request.
    for bad_id in ["", "bad/id", "has space", &"a".repeat(65)] {
        let bad = client
            .post(format!("{base}/api/history"))
            .header("X-Session-Token", &token)
            .json(&make_create_body(bad_id, "create-bad", 0, "ws-bad"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad.status().as_u16(),
            400,
            "expected 400 for invalid id `{bad_id}`"
        );
    }

    // 2. Valid client-supplied ID + op_id creates entry (201 Created, progress_revision=1).
    let client_id = "craft_client-123e4567-e89b-12d3-a456-426614174000";
    let create_op = "op-create-client-1";
    let ws_create_op = "ws-create-client-1";
    let create_resp = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&make_create_body(client_id, create_op, 0, ws_create_op))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status().as_u16(), 201);
    let created: Value = create_resp.json().await.unwrap();
    assert_eq!(created["summary"]["id"], client_id);
    assert_eq!(created["progress_revision"], 1);
    assert_eq!(created["workspace_revision"], 1);
    assert_eq!(created["active_history_id"], client_id);

    // 3. Replaying POST /api/history with the SAME (id, op_id) returns idempotent 200 OK!
    let replay_resp = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&make_create_body(client_id, create_op, 0, ws_create_op))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status().as_u16(), 200);
    let replayed: Value = replay_resp.json().await.unwrap();
    assert_eq!(replayed["summary"]["id"], client_id);
    assert_eq!(replayed["progress_revision"], 1);
    assert_eq!(replayed["workspace_revision"], 1);

    // 4. Colliding POST /api/history with SAME id but DIFFERENT op_id returns 409 Conflict!
    let collide_resp = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&make_create_body(client_id, "different-op", 1, "ws-other"))
        .send()
        .await
        .unwrap();
    assert_eq!(collide_resp.status().as_u16(), 409);

    // 5. Follow immediately with PATCH /api/history/{id}/progress chained onto create_op + ws_create_op
    //    (simulating step 1 clicked while POST was still in flight and replayed after F5!).
    let patched: Value = client
        .patch(format!("{base}/api/history/{client_id}/progress"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "status": "in_progress",
            "spent_ex": 12.5,
            "steps_completed": 1,
            "progress": { "phase": "crafting", "stepCount": 1, "spentEx": 12.5 },
            "expected_progress_revision": 1,
            "progress_op_id": "op-prog-step-1",
            "parent_progress_op_id": create_op,
            "workspace": {
                "expected_revision": 0,
                "state": { "activeTab": "craft", "step": 1 },
                "op_id": "ws-step-1",
                "parent_op_id": ws_create_op
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["summary"]["id"], client_id);
    assert_eq!(patched["progress_revision"], 2);
    assert_eq!(patched["summary"]["steps_completed"], 1);
    assert_eq!(patched["workspace_revision"], 2);

    // 6. Replaying POST /api/history AFTER step 1 was committed MUST still return idempotent 200 OK
    //    without clobbering step 1!
    let late_replay = client
        .post(format!("{base}/api/history"))
        .header("X-Session-Token", &token)
        .json(&make_create_body(client_id, create_op, 0, ws_create_op))
        .send()
        .await
        .unwrap();
    assert_eq!(late_replay.status().as_u16(), 200);
    let late_body: Value = late_replay.json().await.unwrap();
    assert_eq!(late_body["progress_revision"], 2);
    assert_eq!(late_body["summary"]["steps_completed"], 1);
    assert_eq!(late_body["workspace_revision"], 2);

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invalid_portable_craft_net_falls_back_cleanly_on_startup() {
    let dir = fresh_temp_dir("invalid_craft_net");
    let models_dir = dir.join("models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(models_dir.join("craft_net.bin"), b"corrupt-model-bytes").unwrap();

    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://{}", server.addr);
    let client = reqwest::Client::new();
    let status = client
        .get(format!("{base}/api/status"))
        .header("X-Session-Token", &server.token)
        .send()
        .await
        .unwrap();
    assert_eq!(status.status().as_u16(), 200);

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}
