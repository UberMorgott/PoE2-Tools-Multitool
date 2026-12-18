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

    // 8. Impossible fixed-roll min_roll_value (e.g. >= 7 on fixed +5 Lightning, exceeding even
    //    Omen of Sanctification x1.22 cap of 6) -> 422 localized Russian error.
    let impossible_resp = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "allowed_base_ids": [catalog["bases"][5]["base_id"]],
            "ilvl": 82,
            "required": [
                { "mod_group": lightning_lvl["mod_group"], "min_tier": 1, "max_tier": 1, "min_roll_value": 7 }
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
    let limit_msg = AppError::Solver(poe2_solver::SolverError::SearchLimitReached).to_string();
    assert!(
        !limit_msg.contains("solver error:")
            && limit_msg.contains("Недостижимость цели не доказана")
            && !limit_msg.contains("Глубина LAO")
            && limit_msg != unreach_msg,
        "expected distinct Russian SolverError::SearchLimitReached, got: {limit_msg}"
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
        Some("Conquerors of Wraeclast")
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
            primary_unit: None,
        },
    );
    server
        .state
        .update_market_prices(poe2_market::MarketPrices {
            league: "Fate of the Vaal".to_owned(),
            fetched_unix_secs: now_u64,
            source: poe2_market::PriceSource::PoeNinja,
            divine_to_exalted: 1112.0,
            items: fresh_items.clone(),
        });
    assert_eq!(server.state.market_needs_startup_sync(), None);

    server
        .state
        .update_market_prices(poe2_market::MarketPrices {
            league: "Fate of the Vaal".to_owned(),
            fetched_unix_secs: now_u64.saturating_sub(31 * 60),
            source: poe2_market::PriceSource::PoeNinja,
            divine_to_exalted: 1112.0,
            items: fresh_items.clone(),
        });
    assert_eq!(
        server.state.market_needs_startup_sync().as_deref(),
        Some("Fate of the Vaal")
    );

    server
        .state
        .update_market_prices(poe2_market::MarketPrices {
            league: "Fate of the Vaal".to_owned(),
            fetched_unix_secs: now_u64,
            source: poe2_market::PriceSource::Poe2Scout,
            divine_to_exalted: 1112.0,
            items: std::collections::BTreeMap::new(),
        });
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

    // 1. Default GET /api/settings/hotkey returns Ctrl+Shift+F9 + safe presets.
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
    assert_eq!(initial["hotkey"], "Ctrl+Shift+F9");
    let presets = initial["supported_presets"].as_array().unwrap();
    assert!(presets.iter().any(|p| p == "Ctrl+Shift+F9"));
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
                poe2_app::hotkey::HotkeyCommand::Prepare { spec, reply, .. } => {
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
                    ..
                } => {
                    let id = new_id.unwrap_or(0x2042);
                    active_id = id;
                    committed.push((id, spec.canonical().to_owned()));
                    let _ = reply.send(Ok(()));
                }
                poe2_app::hotkey::HotkeyCommand::Abort { reply, .. }
                | poe2_app::hotkey::HotkeyCommand::SetCapturePause { reply, .. } => {
                    let _ = reply.send(());
                }
                poe2_app::hotkey::HotkeyCommand::CommitBatch { reply, .. } => {
                    let _ = reply.send(Ok(()));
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

    // 5. Simulate tray stopping right after Prepare (before Commit): SQLite persists "F11",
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
        .json(&json!({ "hotkey": "F11" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    tray_dropper.join().unwrap();
    assert_eq!(unconfirmed["hotkey"], "F11");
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

#[tokio::test]
async fn interactive_simulator_manual_flow_and_auth() {
    let dir = fresh_temp_dir("sim_manual");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    let white_wand = json!({
        "rarity": "Normal",
        "base_id": 1,
        "ilvl": 82,
        "affixes": [],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });

    // 1. Auth enforced on simulator endpoints (401 without session token).
    let unauth = client
        .post(format!("{base}/api/simulator/actions"))
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": white_wand
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 2. List actions on white wand: transmute legal, exalt illegal, reveal_well illegal.
    let acts: Value = client
        .post(format!("{base}/api/simulator/actions"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": white_wand,
            "allow_astrids_creativity": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let action_list = acts["actions"].as_array().unwrap();
    assert!(
        action_list
            .iter()
            .any(|a| a["action_id"] == "transmute" && a["legal"] == true)
    );
    assert!(
        action_list
            .iter()
            .any(|a| a["action_id"] == "exalt" && a["legal"] == false)
    );
    assert!(
        action_list
            .iter()
            .any(|a| a["action_id"] == "reveal_well" && a["legal"] == false)
    );

    // Deterministic manual flow:
    // transmute -> augment -> regal -> preserved_bone -> reveal_well (3 choices) -> unveil 0 -> light_annul
    let s1: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": white_wand,
            "action_id": "transmute",
            "seed": 42001
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s1["next_item"]["rarity"], "Magic");
    assert_eq!(s1["next_item"]["affixes"].as_array().unwrap().len(), 1);
    assert!(s1["affix_lines"][0]["rolled_value"].as_i64().is_some());
    assert_eq!(s1["seed_used"].as_str(), Some("42001"));

    // JS-safe u64 (> 2^53 - 1) passed as JSON decimal string survives round-trip as a JSON string.
    let big_seed = (u64::MAX - 42).to_string();
    let s1_big: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": white_wand,
            "action_id": "transmute",
            "seed": big_seed
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        s1_big["seed_used"].is_string(),
        "seed_used must serialize as JSON string to avoid IEEE-754 precision loss"
    );
    assert_eq!(s1_big["seed_used"].as_str(), Some(big_seed.as_str()));

    let s2: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s1["next_item"],
            "action_id": "augment",
            "seed": 42002
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s2["next_item"]["rarity"], "Magic");
    assert_eq!(s2["next_item"]["affixes"].as_array().unwrap().len(), 2);

    let s3: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s2["next_item"],
            "action_id": "regal",
            "seed": 42003
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s3["next_item"]["rarity"], "Rare");
    assert_eq!(s3["next_item"]["affixes"].as_array().unwrap().len(), 3);

    let s4: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s3["next_item"],
            "action_id": "preserved_bone",
            "seed": 42004
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s4["next_item"]["affixes"].as_array().unwrap().len(), 4);

    let s5: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s4["next_item"],
            "action_id": "reveal_well",
            "seed": 42005
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let choices = s5["pending_unveil"]["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 3);
    let offer_token_str = s5["pending_unveil"]["offer_token"]
        .as_str()
        .expect("offer_token must serialize as JSON decimal string");
    assert_ne!(offer_token_str.parse::<u64>().unwrap(), 0);
    // All 3 offered families must be distinct (sampling without replacement).
    let mg0 = choices[0]["mod_group"].as_u64().unwrap();
    let mg1 = choices[1]["mod_group"].as_u64().unwrap();
    let mg2 = choices[2]["mod_group"].as_u64().unwrap();
    assert!(mg0 != mg1 && mg1 != mg2 && mg0 != mg2);

    // Repeated `reveal_well` without `pending_unveil` must return the exact same server-stored offer.
    let s5_repeat: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s4["next_item"],
            "action_id": "reveal_well",
            "seed": 999_999
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        s5_repeat["pending_unveil"]["offer_token"],
        s5["pending_unveil"]["offer_token"]
    );
    assert_eq!(
        s5_repeat["pending_unveil"]["choices"][0]["mod_group"],
        s5["pending_unveil"]["choices"][0]["mod_group"]
    );

    // Forged `offer_token: 0` must be rejected with 400 Bad Request over HTTP.
    let mut forged_pending = s5["pending_unveil"].clone();
    forged_pending["offer_token"] = json!(0);
    forged_pending["choices"][0]["tier"] = json!(255);
    forged_pending["choices"][0]["rolled_value"] = json!(2_147_483_647);
    let forged_resp = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s5["next_item"],
            "action_id": "reveal_well",
            "pending_unveil": forged_pending,
            "unveil_choice_index": 0,
            "seed": 42006
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // Mismatched `req.ilvl != current_item.ilvl` must be rejected with 400 Bad Request over HTTP.
    let ilvl_mismatch_resp = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": {
                "rarity": "Normal",
                "base_id": 1,
                "ilvl": 50,
                "affixes": []
            },
            "action_id": "perfect_transmute",
            "seed": 42006
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        ilvl_mismatch_resp.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    // Mismatched `req.base_id != current_item.base_id` must be rejected with 400 Bad Request.
    let base_mismatch_resp = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": {
                "rarity": "Normal",
                "base_id": 2,
                "ilvl": 82,
                "affixes": []
            },
            "action_id": "transmute",
            "seed": "42006"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        base_mismatch_resp.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    // Spoofed `affix.slot` (mismatching catalog Prefix/Suffix) must be rejected with 400 Bad Request.
    let mut spoofed_item = s1["next_item"].clone();
    let orig_slot = spoofed_item["affixes"][0]["slot"]
        .as_str()
        .unwrap_or("Prefix");
    spoofed_item["affixes"][0]["slot"] = json!(if orig_slot == "Prefix" {
        "Suffix"
    } else {
        "Prefix"
    });
    let slot_spoof_resp = client
        .post(format!("{base}/api/simulator/actions"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": spoofed_item
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(slot_spoof_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let s6: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s5["next_item"],
            "action_id": "reveal_well",
            "pending_unveil": s5["pending_unveil"],
            "unveil_choice_index": 0,
            "seed": 42006
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(s6["pending_unveil"].is_null());
    assert_eq!(s6["next_item"]["affixes"].as_array().unwrap().len(), 4);
    assert!(
        s6["next_item"]["affixes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["provenance"] == "Desecrated" && a["mod_group"].as_u64().unwrap() == mg0)
    );

    let s7: Value = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": 1,
            "ilvl": 82,
            "current_item": s6["next_item"],
            "action_id": "light_annul",
            "seed": 42007
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s7["next_item"]["affixes"].as_array().unwrap().len(), 3);
    assert!(
        s7["next_item"]["affixes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["provenance"] != "Desecrated")
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn strategy_auto_tester_single_trace_and_batch_converge() {
    let dir = fresh_temp_dir("sim_strategy");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // Fetch Wand catalog to locate real mod_group IDs.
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
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();
    let cast_speed = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();

    let solve_req = json!({
        "item_class": "Wand",
        "ilvl": 82,
        "required": [
            { "mod_group": spell_dmg, "min_tier": 1, "max_tier": 3 },
            { "mod_group": cast_speed, "min_tier": 1, "max_tier": 3 }
        ],
        "groups": [],
        "budget": 50.0,
        "budget_unit": "div",
        "auto_ilvl": false,
        "auto_base": false,
        "max_states": 4000
    });

    // 1. SingleTrace mode (with > 2^53-1 decimal string seed & max_states > 32,000 parity check)
    let large_seed_str = (u64::MAX - 42).to_string();
    let mut deep_solve_req = solve_req.clone();
    deep_solve_req["max_states"] = json!(48_000);
    let single: Value = client
        .post(format!("{base}/api/simulator/test-strategy"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": deep_solve_req,
            "strategy_kind": "Cheapest",
            "mode": "SingleTrace",
            "seed": large_seed_str
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(single["seed_used"].as_str(), Some(large_seed_str.as_str()));
    assert_eq!(single["graph_max_states"].as_u64(), Some(48_000));
    assert!(single["graph_states_used"].as_u64().unwrap_or(0) > 0);
    assert!(single["graph_truncated"].is_boolean());
    let st = &single["single_trace"];
    assert_eq!(st["goal_achieved"], true);
    assert_eq!(st["hit_step_limit"], false);
    assert_ne!(st["trace"].as_array().unwrap().len(), 0);
    assert!(st["trace"].as_array().unwrap().len() <= 200);
    assert_eq!(
        st["trace"].as_array().unwrap().last().unwrap()["is_goal"],
        true
    );
    assert_ne!(st["final_affix_lines"].as_array().unwrap().len(), 0);
    assert!(st["total_cost_ex"].as_f64().unwrap() > 0.0);
    assert!(single["theoretical_expected_ex"].as_f64().unwrap() > 0.0);

    // 2. Batch { runs: 20 } mode
    let batch_resp: Value = client
        .post(format!("{base}/api/simulator/test-strategy"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "strategy_kind": "Cheapest",
            "mode": { "Batch": { "runs": 20 } },
            "seed": 777_002
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let b = &batch_resp["batch"];
    let theo = batch_resp["theoretical_expected_ex"].as_f64().unwrap();
    let mean = b["mean_ex"].as_f64().unwrap();
    assert_eq!(b["completed_runs"].as_u64().unwrap(), 20);
    assert_eq!(b["censored_runs"].as_u64().unwrap(), 0);
    assert!(b["min_ex"].as_f64().unwrap() <= b["p50_ex"].as_f64().unwrap());
    assert!(b["p50_ex"].as_f64().unwrap() <= b["p90_ex"].as_f64().unwrap());
    assert!(b["p90_ex"].as_f64().unwrap() <= b["max_ex"].as_f64().unwrap());
    assert_ne!(b["luckiest_final_affixes"].as_array().unwrap().len(), 0);
    assert_ne!(b["currency_avg_spent"].as_array().unwrap().len(), 0);
    // 20-run sample mean should be in the same ballpark as exact theoretical expected cost.
    assert!(
        mean > theo * 0.25 && mean < theo * 4.0,
        "batch mean={mean} vs theoretical={theo}"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn round3_p1_simulator_validation_fractured_mark_and_break_even_trade_filters_http_api() {
    let dir = fresh_temp_dir("round3_p1_http");
    {
        let mut cat = poe2_data::build_fallback_wand_catalog();
        cat.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Currency/CurrencyEssenceAbyss".to_owned(),
            item_class_id: "StackableCurrency".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: Some("Сущность Бездны".to_owned()),
            inherits_from: "Metadata/Items/Currency/AbstractCurrency".to_owned(),
            drop_level: 1,
            mod_domain: 0,
            tags: vec!["default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        cat.essences.push(poe2_data::EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyEssenceAbyss".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: Some("Сущность Бездны".to_owned()),
            tier: 1,
            is_perfect: false,
            dds_icon: None,
        });
        let mut store = poe2_data::CatalogStore::open(&dir).unwrap();
        store
            .publish_snapshot("test-round3-abyss-fp", "test-fixture", "0.5.0", &cat)
            .unwrap();
    }
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_dmg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();
    let cast_fam = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap();
    let cast_speed = cast_fam["mod_group"].as_u64().unwrap();

    // 1. Finding #3: bogus mod_group 65531 -> 400 Bad Request on BOTH /actions and /step
    let bogus_group_item = json!({
        "rarity": "Rare",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [{
            "mod_group": 65531,
            "tier": 1,
            "roll_class": 0,
            "provenance": "Normal",
            "slot": "Prefix"
        }]
    });
    let r_act_grp = client
        .post(format!("{base}/api/simulator/actions"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "current_item": bogus_group_item
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_act_grp.status(), reqwest::StatusCode::BAD_REQUEST);

    let r_step_grp = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "current_item": bogus_group_item,
            "action_id": "exalt",
            "seed": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_step_grp.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Finding #3: bogus tier 250 -> 400 Bad Request on BOTH /actions and /step
    let bogus_tier_item = json!({
        "rarity": "Rare",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [{
            "mod_group": spell_dmg,
            "tier": 250,
            "roll_class": 0,
            "provenance": "Normal",
            "slot": "Prefix"
        }]
    });
    let r_act_tier = client
        .post(format!("{base}/api/simulator/actions"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "current_item": bogus_tier_item
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_act_tier.status(), reqwest::StatusCode::BAD_REQUEST);

    let r_step_tier = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "current_item": bogus_tier_item,
            "action_id": "exalt",
            "seed": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_step_tier.status(), reqwest::StatusCode::BAD_REQUEST);

    // 3. Finding #2: Rare with Astrid + Fractured Mark -> Essence of the Abyss disabled on /actions & 400 on /step
    let fractured_mark_item = json!({
        "rarity": "Rare",
        "base_id": base_id,
        "ilvl": 82,
        "astrid_socketed": true,
        "has_open_augment_socket": false,
        "can_add_augment_socket": false,
        "affixes": [
            {
                "mod_group": spell_dmg,
                "tier": 2,
                "roll_class": 0,
                "provenance": "Normal",
                "slot": "Prefix"
            },
            {
                "mod_group": 0,
                "tier": 1,
                "roll_class": 0,
                "provenance": "Fractured",
                "is_crafted": true,
                "special": "MarkOfAbyssalLord",
                "slot": "Suffix"
            }
        ]
    });
    let listed: Value = client
        .post(format!("{base}/api/simulator/actions"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "allow_astrids_creativity": true,
            "current_item": fractured_mark_item
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let abyss_act = listed["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| {
            a["action_id"]
                .as_str()
                .unwrap_or("")
                .contains("essence-of-the-abyss")
        })
        .unwrap();
    assert_eq!(
        abyss_act["legal"], false,
        "Essence of the Abyss must be disabled on Rare with Fractured Mark"
    );
    let abyss_id = abyss_act["action_id"].as_str().unwrap();

    let r_abyss_step = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "allow_astrids_creativity": true,
            "current_item": fractured_mark_item,
            "action_id": abyss_id,
            "seed": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_abyss_step.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. Finding #4: /api/solve with exact T2 Cast Speed emits min+max bounds and 1-mod Fractured Rare shape
    let solved: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "allowed_base_ids": [base_id],
            "ilvl": 82,
            "required": [{ "mod_group": cast_speed, "min_tier": 2, "max_tier": 2 }],
            "groups": [],
            "budget": 50.0,
            "budget_unit": "div",
            "auto_ilvl": false,
            "auto_base": false,
            "check_trade_bases": false,
            "max_states": 4000
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let frac_key = format!("fractured_mod_{cast_speed}");
    let frac_filter = &solved["break_even_trade_filters"][&frac_key];
    assert_eq!(frac_filter["rarity"], "rare");
    assert_eq!(frac_filter["exact_rarity"], "rare");
    assert!(
        frac_filter["max_explicit_mods"].is_null(),
        "fractured_mod_* must allow real 4-6-mod Fractured Rares"
    );
    assert_eq!(frac_filter["direct_trade_url_supported"], false);
    assert!(frac_filter["stat_filters"][0]["min"].as_f64().is_some());
    assert!(frac_filter["stat_filters"][0]["max"].as_f64().is_some());
    assert!(
        frac_filter["expected_affixes"]
            .as_array()
            .is_some_and(|arr| arr.len() == 1 && arr[0]["require_fractured"] == true),
        "fractured_mod break-even filter must include expected_affixes"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn round4_p1_2_simulator_rejects_out_of_range_rolls_and_duplicate_specials_http_api() {
    let dir = fresh_temp_dir("round4_p1_2_http");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_dmg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();
    let cast_speed = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();

    let invalid_cases: Vec<(&str, Value)> = vec![
        (
            "roll_value i32::MAX",
            json!({
                "rarity": "Rare",
                "base_id": base_id,
                "ilvl": 82,
                "affixes": [{
                    "mod_group": spell_dmg,
                    "tier": 1,
                    "roll_class": 0,
                    "provenance": "Normal",
                    "rolled_value": i32::MAX,
                    "slot": "Prefix"
                }]
            }),
        ),
        (
            "two MarkOfAbyssalLord",
            json!({
                "rarity": "Rare",
                "base_id": base_id,
                "ilvl": 82,
                "astrid_socketed": true,
                "affixes": [
                    {
                        "mod_group": 0,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Essence",
                        "is_crafted": true,
                        "special": "MarkOfAbyssalLord",
                        "slot": "Prefix"
                    },
                    {
                        "mod_group": 0,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Essence",
                        "is_crafted": true,
                        "special": "MarkOfAbyssalLord",
                        "slot": "Suffix"
                    }
                ]
            }),
        ),
        (
            "two Fractured affixes",
            json!({
                "rarity": "Rare",
                "base_id": base_id,
                "ilvl": 82,
                "affixes": [
                    {
                        "mod_group": spell_dmg,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Fractured",
                        "slot": "Prefix"
                    },
                    {
                        "mod_group": cast_speed,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Fractured",
                        "slot": "Suffix"
                    }
                ]
            }),
        ),
        (
            "PendingDesecrate on Magic",
            json!({
                "rarity": "Magic",
                "base_id": base_id,
                "ilvl": 82,
                "affixes": [{
                    "mod_group": 0,
                    "tier": 0,
                    "roll_class": 0,
                    "provenance": "Desecrated",
                    "special": { "PendingDesecrate": { "bone": "Preserved", "lich": "None" } },
                    "slot": "Prefix"
                }]
            }),
        ),
        (
            "two crafted mods without Astrid",
            json!({
                "rarity": "Rare",
                "base_id": base_id,
                "ilvl": 82,
                "astrid_socketed": false,
                "affixes": [
                    {
                        "mod_group": spell_dmg,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Essence",
                        "is_crafted": true,
                        "slot": "Prefix"
                    },
                    {
                        "mod_group": cast_speed,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Essence",
                        "is_crafted": true,
                        "slot": "Suffix"
                    }
                ]
            }),
        ),
    ];

    for (label, item) in invalid_cases {
        if label == "two Fractured affixes" {
            let response = client
                .post(format!("{base}/api/simulator/actions"))
                .header("X-Session-Token", &token)
                .json(
                    &json!({"item_class": "Wand", "base_id": base_id, "ilvl": 82,
                    "rule_profile": "Patch10", "current_item": item}),
                )
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
        }
        let r_act = client
            .post(format!("{base}/api/simulator/actions"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "item_class": "Wand",
                "base_id": base_id,
                "ilvl": 82,
                "allow_astrids_creativity": true,
                "rule_profile": "Patch05",
                "current_item": item
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_act.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{label}: /api/simulator/actions must return 400"
        );

        let r_step = client
            .post(format!("{base}/api/simulator/step"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "item_class": "Wand",
                "base_id": base_id,
                "ilvl": 82,
                "allow_astrids_creativity": true,
                "rule_profile": "Patch05",
                "current_item": item,
                "action_id": "exalt",
                "seed": 1
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_step.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{label}: /api/simulator/step must return 400"
        );
    }

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn round4_p1_3_trade_preview_rejects_hybrid_fractured_and_accepts_pure_http_api() {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::routing::{get, post};
    use axum::{Json as AxumJson, Router};

    let dir = fresh_temp_dir("round4_p1_3_trade_http");
    {
        let mut cat = poe2_data::build_fallback_wand_catalog();
        cat.mods.push(poe2_data::ModRecord {
            id: "SpellDamageOnWeapon2".to_owned(),
            name_en: "Apprentice's".to_owned(),
            name_ru: Some("Ученический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 15,
            families: vec!["WeaponCasterDamagePrefix".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "spell_damage_+%".to_owned(),
                min: 25,
                max: 34,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        cat.mods.push(poe2_data::ModRecord {
            id: "SpellDamageAndManaOnWeapon4".to_owned(),
            name_en: "Mage's".to_owned(),
            name_ru: Some("Магический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 20,
            families: vec!["SpellDamageAndMana".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned(), "mana".to_owned()],
            stats: vec![
                poe2_data::ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 30,
                    max: 34,
                },
                poe2_data::ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 28,
                    max: 32,
                },
            ],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        let mut store = poe2_data::CatalogStore::open(&dir).unwrap();
        store
            .publish_snapshot("test-round4-hybrid-fp", "test-fixture", "0.5.0", &cat)
            .unwrap();
    }

    // Local mock Trade2 API returning both:
    //  1) synthetic 1-mod Fractured Rare with hybrid 31% Spell Damage / +31 Mana
    //  2) synthetic 1-mod Fractured Rare with pure 31% Spell Damage
    let mock_trade_router = Router::new()
        .route(
            "/search/poe2/{league}",
            post(|| async {
                AxumJson(json!({
                    "id": "mocksearch1",
                    "result": ["hybrid-fractured-31", "pure-fractured-31"],
                    "total": 2
                }))
            }),
        )
        .route(
            "/fetch/{ids}",
            get(|| async {
                AxumJson(json!({
                    "result": [
                        {
                            "id": "hybrid-fractured-31",
                            "listing": { "price": { "type": "~price", "amount": 1.0, "currency": "divine" } },
                            "item": {
                                "name": "Hybrid Spell Mana Rare",
                                "baseType": "Withered Wand",
                                "ilvl": 82,
                                "frameType": 2,
                                "identified": true,
                                "fractured": true,
                                "corrupted": false,
                                "fracturedMods": ["31% increased Spell Damage", "+31 to maximum Mana"],
                                "explicitMods": [],
                                "extended": {
                                    "hashes": {
                                        "fractured": [
                                            ["fractured.stat_2974417149", [0]],
                                            ["fractured.stat_1050105434", [0]]
                                        ]
                                    }
                                }
                            }
                        },
                        {
                            "id": "pure-fractured-31",
                            "listing": { "price": { "type": "~price", "amount": 1.5, "currency": "divine" } },
                            "item": {
                                "name": "Pure Spell Damage Rare",
                                "baseType": "Withered Wand",
                                "ilvl": 82,
                                "frameType": 2,
                                "identified": true,
                                "fractured": true,
                                "corrupted": false,
                                "fracturedMods": ["31% increased Spell Damage"],
                                "explicitMods": [],
                                "extended": {
                                    "hashes": {
                                        "fractured": [
                                            ["fractured.stat_2974417149", [0]]
                                        ]
                                    }
                                }
                            }
                        }
                    ]
                }))
            }),
        );
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_trade_router).await;
    });

    let app_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let token = poe2_app::generate_session_token().unwrap();
    let mut app_state =
        poe2_app::AppState::initialize(dir.clone(), token.clone(), app_addr.port(), None).unwrap();
    Arc::get_mut(&mut app_state).unwrap().trade2_client = poe2_market::Trade2Client::new(
        poe2_market::RateLimiter::new(Duration::ZERO, Duration::ZERO),
    )
    .unwrap()
    .with_api_base(format!("http://127.0.0.1:{}", mock_addr.port()));
    let app_router = poe2_app::build_router(Arc::clone(&app_state));
    let app_handle = tokio::spawn(async move {
        let _ = axum::serve(app_listener, app_router).await;
    });

    let base = format!("http://127.0.0.1:{}", app_addr.port());
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let pure_spell_fam = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| {
            f["primary_stat_id"] == "spell_damage_+%"
                && f["tiers"]
                    .as_array()
                    .is_some_and(|ts| ts.iter().all(|t| t["stats"].as_array().unwrap().len() == 1))
        })
        .unwrap();
    let spell_mg = pure_spell_fam["mod_group"].as_u64().unwrap();
    let target_tier = pure_spell_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["stats"][0]["min"] == 25 && t["stats"][0]["max"] == 34)
        .unwrap()["tier"]
        .as_u64()
        .unwrap();

    // 1. Solve for exact pure Spell Damage 25-34% -> inspect emitted break_even_trade_filters
    let solved: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "allowed_base_ids": [base_id],
            "ilvl": 82,
            "required": [{ "mod_group": spell_mg, "min_tier": target_tier, "max_tier": target_tier }],
            "groups": [],
            "budget": 50.0,
            "budget_unit": "div",
            "auto_ilvl": false,
            "auto_base": false,
            "check_trade_bases": false,
            "max_states": 4000
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let frac_key = format!("fractured_mod_{spell_mg}");
    let frac_filter = &solved["break_even_trade_filters"][&frac_key];
    assert_eq!(
        frac_filter["expected_affixes"][0]["family_key"],
        pure_spell_fam["family_key"]
    );
    assert_eq!(frac_filter["expected_affixes"][0]["roll_min"], 25);
    assert_eq!(frac_filter["expected_affixes"][0]["roll_max"], 34);
    assert_eq!(
        frac_filter["expected_affixes"][0]["require_fractured"],
        true
    );

    // 2. Forward the emitted break-even filter to POST /api/trade/preview
    let preview: Value = client
        .post(format!("{base}/api/trade/preview"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "league": "Standard",
            "item_class": "Wand",
            "trade_category": frac_filter["trade_category"],
            "base_name": frac_filter["base_name"],
            "rarity": frac_filter["rarity"],
            "fractured_only": frac_filter["fractured_only"],
            "fractured_mod": frac_filter["fractured_mod"],
            "fractured_min_value": frac_filter["fractured_min_value"],
            "stat_filters": frac_filter["stat_filters"],
            "expected_affixes": frac_filter["expected_affixes"],
            "require_uncorrupted": frac_filter["require_uncorrupted"],
            "max_explicit_mods": frac_filter["max_explicit_mods"],
            "exact_rarity": frac_filter["exact_rarity"],
            "direct_trade_url_supported": frac_filter["direct_trade_url_supported"],
            "min_ilvl": frac_filter["min_ilvl"],
            "max_lots": 6,
            "online_only": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(preview["direct_trade_url_supported"], false);
    assert_eq!(preview["browser_url"], "");
    let listings = preview["listings"].as_array().unwrap();
    assert_eq!(
        listings.len(),
        1,
        "ONLY the pure 31% Spell Damage lot must survive; hybrid 31% Spell Damage / +31 Mana must be rejected, got: {listings:?}"
    );
    assert_eq!(listings[0]["listing_id"], "pure-fractured-31");

    app_handle.abort();
    mock_handle.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn round5_p1_1_http_simulator_rejects_spoofed_roll_class_without_rolled_value() {
    let dir = fresh_temp_dir("round5_p1_1_http_roll_class");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let spell_fam = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap();
    let spell_mg = spell_fam["mod_group"].as_u64().unwrap();
    let t1 = spell_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tier"] == 1)
        .unwrap();
    let t1_min = t1["stats"][0]["min"].as_i64().unwrap();
    let t1_max = t1["stats"][0]["max"].as_i64().unwrap();
    assert!(t1_min < t1_max);

    let call_actions = |rolled_value: Option<i64>, roll_class: u8| {
        let client = client.clone();
        let url = format!("{base}/api/simulator/actions");
        let token = token.clone();
        async move {
            client
                .post(&url)
                .header("X-Session-Token", &token)
                .json(&json!({
                    "item_class": "Wand",
                    "base_id": base_id,
                    "ilvl": 82,
                    "current_item": {
                        "rarity": "Magic",
                        "base_id": base_id,
                        "ilvl": 82,
                        "affixes": [{
                            "mod_group": spell_mg,
                            "tier": 1,
                            "roll_class": roll_class,
                            "provenance": "Normal",
                            "rolled_value": rolled_value,
                            "is_crafted": false,
                            "special": "None",
                            "slot": "Prefix"
                        }],
                        "corrupted": false,
                        "mirrored": false,
                        "astrid_socketed": false,
                        "has_open_augment_socket": false,
                        "can_add_augment_socket": true
                    },
                    "goal_required": [{
                        "mod_group": spell_mg,
                        "min_tier": 1,
                        "max_tier": 1,
                        "min_roll_value": t1_max
                    }],
                    "goal_groups": []
                }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // Spoofed roll_class=255 with rolled_value=null MUST return goal_achieved == false.
    let forged_null = call_actions(None, 255).await;
    assert_eq!(
        forged_null["goal_achieved"], false,
        "HTTP /api/simulator/actions MUST NOT forge goal completion for rolled_value: null, roll_class: 255"
    );

    // Spoofed roll_class=255 with rolled_value below min_roll_value MUST return goal_achieved == false.
    let forged_low = call_actions(Some(t1_min), 255).await;
    assert_eq!(forged_low["goal_achieved"], false);

    // Valid rolled_value >= min_roll_value with roll_class=0 MUST return goal_achieved == true.
    let valid_high = call_actions(Some(t1_max), 0).await;
    assert_eq!(valid_high["goal_achieved"], true);

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn round6_p1_test_strategy_ignores_spoofed_roll_class_and_handles_i32_min_threshold() {
    let dir = fresh_temp_dir("round6_p1_http");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let spell_fam = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap();
    let spell_mg = spell_fam["mod_group"].as_u64().unwrap();
    let cast_fam = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap();
    let cast_mg = cast_fam["mod_group"].as_u64().unwrap();
    let cast_t1_min = cast_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tier"] == 1)
        .unwrap()["stats"][0]["min"]
        .as_i64()
        .unwrap();
    let t1 = spell_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tier"] == 1)
        .unwrap();
    let t1_min = t1["stats"][0]["min"].as_i64().unwrap();
    let t1_max = t1["stats"][0]["max"].as_i64().unwrap();
    assert!(t1_min < t1_max);

    // 1. Finding 1: `/api/simulator/test-strategy` with `rolled_value: null, roll_class: 255`
    //    MUST NOT report `goal_achieved = true` for `0 Ex` — must match `roll_class: 0`.
    let run_test_strategy = |rolled_value: Option<i64>, roll_class: u8| {
        let client = client.clone();
        let url = format!("{base}/api/simulator/test-strategy");
        let token = token.clone();
        async move {
            client
                .post(&url)
                .header("X-Session-Token", &token)
                .json(&json!({
                    "solve_request": {
                        "item_class": "Wand",
                        "base_id": base_id,
                        "ilvl": 82,
                        "auto_ilvl": false,
                        "auto_base": false,
                        "required": [{
                            "mod_group": spell_mg,
                            "min_tier": 1,
                            "max_tier": 1,
                            "min_roll_value": t1_max
                        }],
                        "groups": [],
                        "budget": 500.0,
                        "budget_unit": "div",
                        "max_states": 4096,
                        "current_item": {
                            "rarity": "Rare",
                            "base_id": base_id,
                            "ilvl": 82,
                            "affixes": [{
                                "mod_group": spell_mg,
                                "tier": 1,
                                "roll_class": roll_class,
                                "provenance": "Normal",
                                "rolled_value": rolled_value,
                                "is_crafted": false,
                                "special": "None",
                                "slot": "Prefix"
                            }],
                            "corrupted": false,
                            "mirrored": false,
                            "astrid_socketed": false,
                            "has_open_augment_socket": false,
                            "can_add_augment_socket": true
                        }
                    },
                    "strategy_kind": "Cheapest",
                    "mode": "SingleTrace",
                    "seed": 123_456
                }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    let spoofed = run_test_strategy(None, 255).await;
    let honest_unknown = run_test_strategy(None, 0).await;
    let honest_max = run_test_strategy(Some(t1_max), 0).await;

    let spoofed_theo = spoofed["theoretical_expected_ex"].as_f64().unwrap();
    let honest_theo = honest_unknown["theoretical_expected_ex"].as_f64().unwrap();
    assert!(
        spoofed_theo > 0.0,
        "spoofed roll_class=255 with rolled_value=null MUST require crafting (expected > 0 Ex, got {spoofed_theo})"
    );
    assert!(
        (spoofed_theo - honest_theo).abs() < 1e-9,
        "spoofed roll_class=255 ({spoofed_theo}) MUST match roll_class=0 ({honest_theo})"
    );
    assert!(
        spoofed["single_trace"]["total_cost_ex"].as_f64().unwrap() > 0.0,
        "spoofed roll_class=255 MUST NOT achieve goal for 0 Ex"
    );
    assert_eq!(
        spoofed["single_trace"]["total_cost_ex"],
        honest_unknown["single_trace"]["total_cost_ex"]
    );
    assert_eq!(honest_max["single_trace"]["goal_achieved"], true);
    assert_eq!(honest_max["theoretical_expected_ex"].as_f64().unwrap(), 0.0);
    assert_eq!(
        honest_max["single_trace"]["total_cost_ex"]
            .as_f64()
            .unwrap(),
        0.0
    );

    // 2. Finding 2: `min_roll_value: i32::MIN` (`-2_147_483_648`) MUST succeed without HTTP 500 or
    //    integer overflow on both `/api/simulator/step` (`greater_exaltation_exalt`) and
    //    `/api/simulator/test-strategy`.
    let step_resp = client
        .post(format!("{base}/api/simulator/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "action_id": "greater_exaltation_exalt",
            "seed": 999,
            "current_item": {
                "rarity": "Rare",
                "base_id": base_id,
                "ilvl": 82,
                "affixes": [{
                    "mod_group": cast_mg,
                    "tier": 1,
                    "roll_class": 0,
                    "provenance": "Normal",
                    "rolled_value": cast_t1_min,
                    "is_crafted": false,
                    "special": "None",
                    "slot": "Suffix"
                }],
                "corrupted": false,
                "mirrored": false,
                "astrid_socketed": false,
                "has_open_augment_socket": false,
                "can_add_augment_socket": true
            },
            "goal_required": [
                {
                    "mod_group": spell_mg,
                    "min_tier": 1,
                    "max_tier": 3,
                    "min_roll_value": i32::MIN
                },
                {
                    "mod_group": cast_mg,
                    "min_tier": 1,
                    "max_tier": 3
                }
            ],
            "goal_groups": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        step_resp.status(),
        reqwest::StatusCode::OK,
        "greater_exaltation_exalt with min_roll_value=i32::MIN MUST return 200 OK"
    );

    let strategy_i32_min = client
        .post(format!("{base}/api/simulator/test-strategy"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": {
                "item_class": "Wand",
                "base_id": base_id,
                "ilvl": 82,
                "auto_ilvl": false,
                "auto_base": false,
                "required": [
                    {
                        "mod_group": spell_mg,
                        "min_tier": 1,
                        "max_tier": 3,
                        "min_roll_value": i32::MIN
                    },
                    {
                        "mod_group": cast_mg,
                        "min_tier": 1,
                        "max_tier": 3
                    }
                ],
                "groups": [],
                "budget": 50.0,
                "budget_unit": "div",
                "max_states": 4096,
                "current_item": {
                    "rarity": "Rare",
                    "base_id": base_id,
                    "ilvl": 82,
                    "affixes": [{
                        "mod_group": cast_mg,
                        "tier": 1,
                        "roll_class": 0,
                        "provenance": "Normal",
                        "rolled_value": cast_t1_min,
                        "is_crafted": false,
                        "special": "None",
                        "slot": "Suffix"
                    }],
                    "corrupted": false,
                    "mirrored": false,
                    "astrid_socketed": false,
                    "has_open_augment_socket": false,
                    "can_add_augment_socket": true
                }
            },
            "strategy_kind": "Cheapest",
            "mode": "SingleTrace",
            "seed": 777
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        strategy_i32_min.status(),
        reqwest::StatusCode::OK,
        "test-strategy with min_roll_value=i32::MIN MUST return 200 OK without overflow"
    );
    let strategy_json: Value = strategy_i32_min.json().await.unwrap();
    assert_eq!(strategy_json["single_trace"]["goal_achieved"], true);

    // 4. Round-7 P1: `/api/solve` MUST reject out-of-range `rolled_value: i32::MAX` with 400
    //    before `already_on_item` / `continue_current` can accept it for 0 Ex.
    let solve_oob_roll = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "item_class": "Wand",
            "base_id": base_id,
            "ilvl": 82,
            "auto_ilvl": false,
            "auto_base": false,
            "selected_base_ids": [base_id],
            "required": [{
                "mod_group": spell_mg,
                "min_tier": 1,
                "max_tier": 1,
                "min_roll_value": t1_max
            }],
            "groups": [],
            "budget": 50.0,
            "budget_unit": "div",
            "max_states": 4096,
            "current_item": {
                "rarity": "Magic",
                "base_id": base_id,
                "ilvl": 82,
                "affixes": [{
                    "mod_group": spell_mg,
                    "tier": 1,
                    "roll_class": 0,
                    "provenance": "Normal",
                    "rolled_value": i32::MAX,
                    "is_crafted": false,
                    "special": "None",
                    "slot": "Prefix"
                }],
                "corrupted": false,
                "mirrored": false,
                "astrid_socketed": false,
                "has_open_augment_socket": false,
                "can_add_augment_socket": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        solve_oob_roll.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "/api/solve MUST reject out-of-range rolled_value=i32::MAX with 400 Bad Request"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn solved_graph_cache_serves_copilot_and_simulator_with_exact_parity_and_invalidation() {
    let dir = fresh_temp_dir("solved_graph_cache_http");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_fam = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap();
    let cast_fam = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap();
    let spell_mg = spell_fam["mod_group"].as_u64().unwrap();
    let cast_mg = cast_fam["mod_group"].as_u64().unwrap();
    let first_mod_id = spell_fam["tiers"][0]["mod_id"].as_str().unwrap().to_owned();

    let solve_req = json!({
        "item_class": "Wand",
        "allowed_base_ids": [base_id],
        "ilvl": 82,
        "auto_ilvl": false,
        "auto_base": false,
        "check_trade_bases": false,
        "allow_fracturing": false,
        "allow_desecration": false,
        "required": [
            { "mod_group": spell_mg, "min_tier": 1, "max_tier": 3 },
            { "mod_group": cast_mg, "min_tier": 1, "max_tier": 3 }
        ],
        "groups": [],
        "budget": 50.0,
        "budget_unit": "div",
        "mc_rollouts": 200,
        "max_states": 4000
    });

    // 1. `/api/solve` returns a non-empty CSPRNG hex `solve_id` and populates `SolvedGraphCache`.
    let solve_resp: Value = client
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
    let solve_id = solve_resp["solve_id"]
        .as_str()
        .expect("/api/solve MUST return non-empty solve_id")
        .to_owned();
    assert_eq!(
        solve_id.len(),
        64,
        "solve_id must be a 64-char CSPRNG hex token"
    );
    assert!(solve_id.bytes().all(|b| b.is_ascii_hexdigit()));
    {
        let cache_guard = server.state.solved_cache.lock().unwrap();
        let cached = cache_guard
            .as_ref()
            .expect("SolvedGraphCache must be populated after /api/solve");
        assert_eq!(cached.solve_id, solve_id);
        assert!(cached.policies.len() >= 5);
    }

    // 2. `/api/copilot/step` with `cached_solve_id` and `strategy_kind` hits cache and returns
    //    identical recommendation to uncached solve (both Cheapest and Fastest!).
    let live_item = json!({
        "rarity": "Magic",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [{
            "mod_group": spell_mg,
            "tier": 1,
            "roll_class": 0,
            "provenance": "Normal",
            "is_crafted": false,
            "special": "None",
            "slot": "Prefix"
        }],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });

    for strategy_kind in ["Cheapest", "Fastest"] {
        let cached_step: Value = client
            .post(format!("{base}/api/copilot/step"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "live_item": live_item,
                "desecration_choices": [],
                "cached_solve_id": solve_id,
                "strategy_kind": strategy_kind
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();

        let uncached_step: Value = client
            .post(format!("{base}/api/copilot/step"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "live_item": live_item,
                "desecration_choices": [],
                "strategy_kind": strategy_kind
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();

        assert_eq!(cached_step["done"], uncached_step["done"]);
        assert_eq!(
            cached_step["action_id"], uncached_step["action_id"],
            "{strategy_kind}: cached copilot action must match uncached"
        );
        assert!(
            (cached_step["step_cost_ex"].as_f64().unwrap()
                - uncached_step["step_cost_ex"].as_f64().unwrap())
            .abs()
                < 1e-6
        );
        assert!(
            (cached_step["remaining_expected_cost_ex"].as_f64().unwrap()
                - uncached_step["remaining_expected_cost_ex"]
                    .as_f64()
                    .unwrap())
            .abs()
                < 1e-4,
            "{strategy_kind}: cached remaining_expected_cost_ex must match uncached"
        );
        assert!(
            (cached_step["remaining_expected_steps"].as_f64().unwrap()
                - uncached_step["remaining_expected_steps"].as_f64().unwrap())
            .abs()
                < 1e-4,
            "{strategy_kind}: cached remaining_expected_steps must match uncached"
        );
        assert_eq!(
            cached_step["clickable_outcomes"], uncached_step["clickable_outcomes"],
            "{strategy_kind}: cached clickable_outcomes must match uncached"
        );
    }

    // 3. Off-graph `Ctrl+C` item (Fractured Rare when `allow_fracturing == false`) with
    //    `cached_solve_id` transparently falls back and matches uncached!
    let off_graph_item = json!({
        "rarity": "Rare",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [{
            "mod_group": spell_mg,
            "tier": 1,
            "roll_class": 0,
            "provenance": "Fractured",
            "is_crafted": false,
            "special": "None",
            "slot": "Prefix"
        }],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });
    let off_cached: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": off_graph_item,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let off_uncached: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": off_graph_item,
            "desecration_choices": [],
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(off_cached["action_id"], off_uncached["action_id"]);
    assert!(off_cached["action_id"].is_string());

    // 4. `/api/simulator/test-strategy` with `cached_solve_id` hits cache and produces IDENTICAL
    //    `SingleTrace` and `Batch` results to uncached solve with the exact same seed!
    for strategy_kind in ["Cheapest", "BudgetSafe"] {
        let single_cached: Value = client
            .post(format!("{base}/api/simulator/test-strategy"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "strategy_kind": strategy_kind,
                "mode": "SingleTrace",
                "seed": "123456789",
                "max_steps_per_run": 5000,
                "cached_solve_id": solve_id
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let single_uncached: Value = client
            .post(format!("{base}/api/simulator/test-strategy"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "strategy_kind": strategy_kind,
                "mode": "SingleTrace",
                "seed": "123456789",
                "max_steps_per_run": 5000
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            single_cached["single_trace"], single_uncached["single_trace"],
            "{strategy_kind}: cached SingleTrace must be bit-for-bit identical to uncached"
        );
        assert_eq!(single_cached["seed_used"], single_uncached["seed_used"]);
        assert_eq!(
            single_cached["theoretical_p50_ex"],
            single_uncached["theoretical_p50_ex"]
        );
        assert_eq!(
            single_cached["theoretical_p90_ex"],
            single_uncached["theoretical_p90_ex"]
        );
        assert!(
            (single_cached["theoretical_expected_ex"].as_f64().unwrap()
                - single_uncached["theoretical_expected_ex"].as_f64().unwrap())
            .abs()
                < 1e-11,
            "{strategy_kind}: cached theoretical_expected_ex must match uncached"
        );

        let batch_cached: Value = client
            .post(format!("{base}/api/simulator/test-strategy"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "strategy_kind": strategy_kind,
                "mode": { "Batch": { "runs": 12 } },
                "seed": "987654321",
                "max_steps_per_run": 5000,
                "cached_solve_id": solve_id
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let batch_uncached: Value = client
            .post(format!("{base}/api/simulator/test-strategy"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "strategy_kind": strategy_kind,
                "mode": { "Batch": { "runs": 12 } },
                "seed": "987654321",
                "max_steps_per_run": 5000
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            batch_cached["batch"], batch_uncached["batch"],
            "{strategy_kind}: cached Batch must be bit-for-bit identical to uncached"
        );
        assert_eq!(batch_cached["seed_used"], batch_uncached["seed_used"]);
        assert_eq!(
            batch_cached["theoretical_p50_ex"],
            batch_uncached["theoretical_p50_ex"]
        );
        assert_eq!(
            batch_cached["theoretical_p90_ex"],
            batch_uncached["theoretical_p90_ex"]
        );
        assert!(
            (batch_cached["theoretical_expected_ex"].as_f64().unwrap()
                - batch_uncached["theoretical_expected_ex"].as_f64().unwrap())
            .abs()
                < 1e-11,
            "{strategy_kind}: cached batch theoretical_expected_ex must match uncached"
        );
    }

    // 5. Weight override invalidates `SolvedGraphCache`, and stale `cached_solve_id` still falls
    //    back cleanly without error.
    let _override_resp: Value = client
        .post(format!("{base}/api/weights/override"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "mod_id": first_mod_id,
            "base_tag": "wand",
            "weight": 1500.0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        server.state.solved_cache.lock().unwrap().is_none(),
        "weight override MUST invalidate SolvedGraphCache"
    );
    let post_weight_step: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": live_item,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(post_weight_step["action_id"].is_string());

    // 6. Re-solving generates a fresh distinct `solve_id` and repopulates cache; market price
    //    mutation invalidates it cleanly.
    let solve_resp2: Value = client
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
    let solve_id2 = solve_resp2["solve_id"].as_str().unwrap().to_owned();
    assert_ne!(solve_id2, solve_id, "new solve must issue a fresh solve_id");
    assert!(server.state.solved_cache.lock().unwrap().is_some());

    // Same-league background `poe.ninja` price update MUST preserve active `SolvedGraphCache`!
    let mut same_league_prices = (*server.state.current_data_snapshot().unwrap().prices).clone();
    same_league_prices.divine_to_exalted += 42.0;
    server.state.update_market_prices(same_league_prices);
    assert!(
        server.state.solved_cache.lock().unwrap().is_some(),
        "same-league background price sync MUST NOT invalidate SolvedGraphCache"
    );

    // Switching to a different league MUST invalidate `SolvedGraphCache` (RAM + disk).
    let mut other_league_prices = (*server.state.current_data_snapshot().unwrap().prices).clone();
    other_league_prices.league = "Hardcore".to_owned();
    server.state.update_market_prices(other_league_prices);
    assert!(
        server.state.solved_cache.lock().unwrap().is_none(),
        "league change MUST invalidate SolvedGraphCache"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cached_copilot_step_rejects_mutated_solve_request_fields() {
    let dir = fresh_temp_dir("cached_copilot_full_req_match");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_mg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();
    let cast_mg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "base_cast_speed_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();

    let solve_req = json!({
        "item_class": "Wand",
        "allowed_base_ids": [base_id],
        "ilvl": 82,
        "auto_ilvl": false,
        "auto_base": false,
        "check_trade_bases": false,
        "use_neural_guide": true,
        "allow_fracturing": false,
        "allow_desecration": false,
        "required": [
            { "mod_group": spell_mg, "min_tier": 1, "max_tier": 3 },
            { "mod_group": cast_mg, "min_tier": 1, "max_tier": 3 }
        ],
        "groups": [],
        "budget": 50.0,
        "budget_unit": "div",
        "mc_rollouts": 200,
        "max_states": 4000
    });

    let solve_resp: Value = client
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
    let solve_id = solve_resp["solve_id"].as_str().unwrap().to_owned();
    assert!(
        solve_resp["step1_offer_previews"].is_object(),
        "/api/solve must expose step1_offer_previews map"
    );

    // Replace the cached policy's `monetary_values` with a distinguishable sentinel (`999_999.0`)
    // so any cache HIT returns `999_999.0` while any cache MISS falls back and returns real cost.
    let sentinel_ex: f64 = 999_999.0;
    {
        let mut guard = server.state.solved_cache.lock().unwrap();
        let orig = guard.as_ref().expect("cache must be populated");
        let mut policies = orig.policies.clone();
        for pol in policies.values_mut() {
            for v in &mut pol.monetary_values {
                if v.is_finite() {
                    *v = sentinel_ex;
                }
            }
        }
        *guard = Some(std::sync::Arc::new(poe2_app::server::CachedSolvedBundle {
            solve_id: orig.solve_id.clone(),
            data_revision: orig.data_revision,
            data_snapshot: std::sync::Arc::clone(&orig.data_snapshot),
            item_class_id: orig.item_class_id,
            original_req: orig.original_req.clone(),
            final_req: orig.final_req.clone(),
            original_req_json: orig.original_req_json.clone(),
            final_req_json: orig.final_req_json.clone(),
            built: orig.built.clone(),
            pool: orig.pool.clone(),
            config: orig.config.clone(),
            dto: orig.dto.clone(),
            best_base_id: orig.best_base_id,
            best_base_name_en: orig.best_base_name_en.clone(),
            best_base_name_ru: orig.best_base_name_ru.clone(),
            effective_ilvl: orig.effective_ilvl,
            divine_to_exalted: orig.divine_to_exalted,
            policies,
        }));
    }

    let live_item = json!({
        "rarity": "Magic",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [{
            "mod_group": spell_mg,
            "tier": 1,
            "roll_class": 0,
            "provenance": "Normal",
            "is_crafted": false,
            "special": "None",
            "slot": "Prefix"
        }],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });

    // Exact unchanged SolveRequest -> cache HIT (returns sentinel cost).
    let hit_resp: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": live_item,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        (hit_resp["remaining_expected_cost_ex"].as_f64().unwrap() - sentinel_ex).abs() < 1e-6,
        "unmodified SolveRequest must hit SolvedGraphCache"
    );

    // Mutating ANY of `max_states`, `mc_rollouts`, `use_neural_guide`, `check_trade_bases`
    // with the same `cached_solve_id` MUST cause a cache MISS (never serve stale sentinel!).
    for (field, mutated_val) in [
        ("max_states", json!(2000)),
        ("mc_rollouts", json!(100)),
        ("use_neural_guide", json!(false)),
        ("check_trade_bases", json!(true)),
    ] {
        let mut mutated_req = solve_req.clone();
        mutated_req[field] = mutated_val;
        let miss_resp: Value = client
            .post(format!("{base}/api/copilot/step"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": mutated_req,
                "live_item": live_item,
                "desecration_choices": [],
                "cached_solve_id": solve_id,
                "strategy_kind": "Cheapest"
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let rem = miss_resp["remaining_expected_cost_ex"].as_f64().unwrap();
        assert!(
            (rem - sentinel_ex).abs() > 1.0,
            "mutating `{field}` with same cached_solve_id MUST miss cache (got {rem})"
        );
    }

    // Round-2 P1 #1: reserved `entry_offers` id `white_base` MUST be rejected with 400 Bad Request
    // (even for `FinishedItem`), so only the built-in clean white base can produce `buy_white_base`.
    let mut spoofed_white_req = solve_req.clone();
    spoofed_white_req["entry_offers"] = json!([{
        "id": "white_base",
        "name_en": "Spoofed Finished Wand",
        "name_ru": "Подменённый жезл",
        "kind": "FinishedItem",
        "rarity": "Rare",
        "affixes": [],
        "price_ex": 1.0,
        "repeatable": false
    }]);
    let spoofed_resp = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&spoofed_white_req)
        .send()
        .await
        .unwrap();
    assert_eq!(
        spoofed_resp.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "custom entry_offers with reserved id `white_base` MUST return 400"
    );

    // Round-2 P1 #2: omitted `live_item.ilvl` resolves via `solve_request.ilvl` on BOTH cached and
    // uncached paths — if cached `effective_ilvl` differs (e.g. auto-picked ilvl != req.ilvl),
    // omitted `live_item.ilvl` MUST miss cache instead of silently serving the cached auto-ilvl!
    let mut auto_ilvl_req = solve_req.clone();
    auto_ilvl_req["auto_ilvl"] = json!(true);
    auto_ilvl_req["ilvl"] = json!(90);
    let auto_solve: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&auto_ilvl_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let auto_solve_id = auto_solve["solve_id"].as_str().unwrap().to_owned();
    let chosen_ilvl = auto_solve["auto_ilvl_chosen"].as_u64().unwrap();
    assert_ne!(
        chosen_ilvl, 90,
        "auto_ilvl must pick a lower optimal ilvl than 90 for this test"
    );
    // Inject sentinel into the newly cached auto-ilvl bundle
    {
        let mut guard = server.state.solved_cache.lock().unwrap();
        let orig = guard.as_ref().expect("auto-ilvl cache must be populated");
        let mut policies = orig.policies.clone();
        for pol in policies.values_mut() {
            for v in &mut pol.monetary_values {
                if v.is_finite() {
                    *v = sentinel_ex;
                }
            }
        }
        *guard = Some(std::sync::Arc::new(poe2_app::server::CachedSolvedBundle {
            solve_id: orig.solve_id.clone(),
            data_revision: orig.data_revision,
            data_snapshot: std::sync::Arc::clone(&orig.data_snapshot),
            item_class_id: orig.item_class_id,
            original_req: orig.original_req.clone(),
            final_req: orig.final_req.clone(),
            original_req_json: orig.original_req_json.clone(),
            final_req_json: orig.final_req_json.clone(),
            built: orig.built.clone(),
            pool: orig.pool.clone(),
            config: orig.config.clone(),
            dto: orig.dto.clone(),
            best_base_id: orig.best_base_id,
            best_base_name_en: orig.best_base_name_en.clone(),
            best_base_name_ru: orig.best_base_name_ru.clone(),
            effective_ilvl: orig.effective_ilvl,
            divine_to_exalted: orig.divine_to_exalted,
            policies,
        }));
    }
    let live_no_ilvl = json!({
        "rarity": "Magic",
        "base_id": base_id,
        "ilvl": null,
        "affixes": [],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });
    let no_ilvl_resp: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": auto_ilvl_req,
            "live_item": live_no_ilvl,
            "desecration_choices": [],
            "cached_solve_id": auto_solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let no_ilvl_rem = no_ilvl_resp["remaining_expected_cost_ex"].as_f64().unwrap();
    assert!(
        (no_ilvl_rem - sentinel_ex).abs() > 1.0,
        "omitted live_item.ilvl (resolving to req.ilvl=90 != cached {chosen_ilvl}) MUST miss cache"
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fractured_4mod_rare_accepted_and_p2sc_disk_cache_survives_restart_and_price_sync() {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::routing::{get, post};

    let dir = fresh_temp_dir("p2sc_restart_and_frac_4mod");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let base_name_en = catalog["bases"][0]["name_en"].as_str().unwrap().to_owned();
    let cast_fam = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| {
            f["primary_stat_id"]
                .as_str()
                .is_some_and(|s| s.contains("cast_speed"))
        })
        .unwrap();
    assert_eq!(cast_fam["can_desecrate"], true);
    let cast_mg = cast_fam["mod_group"].as_u64().unwrap();
    let t2_tier = cast_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tier"] == 2)
        .unwrap();
    let t2_val = t2_tier["stats"][0]["min"].as_i64().unwrap();
    let t1_val = cast_fam["tiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tier"] == 1)
        .unwrap()["stats"][0]["max"]
        .as_i64()
        .unwrap();

    // 1. Solve -> verify `fractured_mod_*` has `max_explicit_mods: null` and `P2SC` disk cache writes.
    let solve_req = json!({
        "item_class": "Wand",
        "base_id": base_id,
        "ilvl": 82,
        "required": [{ "mod_group": cast_mg, "min_tier": 2, "max_tier": 2 }],
        "groups": [],
        "budget": 50.0,
        "budget_unit": "div",
        "auto_ilvl": false,
        "auto_base": false,
        "allow_fracturing": true,
        "allow_desecration": false,
        "check_trade_bases": false,
        "max_states": 512,
        "mc_rollouts": 16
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
    let solve_id = solved["solve_id"].as_str().unwrap().to_owned();
    let frac_filter = &solved["break_even_trade_filters"][format!("fractured_mod_{cast_mg}")];
    assert!(frac_filter["max_explicit_mods"].is_null());

    // Wait for async background P2SC disk cache write to complete (up to 5s).
    let cache_path = poe2_app::disk_cache::DiskCacheManager::cache_path(&dir);
    for _ in 0..100 {
        if cache_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        cache_path.exists(),
        "P2SC disk cache file must be written after /api/solve"
    );

    // 2. Capture baseline Copilot output, then apply same-league background price sync -> cache stays valid!
    let live_normal = json!({
        "rarity": "Normal",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });
    let cop_before: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": live_normal,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        cop_before["clickable_outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["diff_ru"].is_string() && o["diff_en"].is_string())
    );

    let mut bumped_prices = (*server.state.current_data_snapshot().unwrap().prices).clone();
    bumped_prices.divine_to_exalted = 999.0;
    server.state.update_market_prices(bumped_prices);
    assert!(server.state.solved_cache.lock().unwrap().is_some());

    // 3. Shutdown server & start a brand-new server pointing to the same `data_dir` (simulated restart!).
    server.state.request_shutdown();
    let _ = server.join_handle.await;

    let server2 = start_server(dir.clone(), None).await.unwrap();
    let base2 = format!("http://127.0.0.1:{}", server2.addr.port());
    let token2 = server2.token.clone();
    assert!(
        server2.state.solved_cache.lock().unwrap().is_none(),
        "fresh restart begins with empty RAM cache"
    );

    let cop_after_restart: Value = client
        .post(format!("{base2}/api/copilot/step"))
        .header("X-Session-Token", &token2)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": live_normal,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cop_after_restart["action_id"], cop_before["action_id"]);
    assert!(
        (cop_after_restart["remaining_expected_cost_ex"]
            .as_f64()
            .unwrap()
            - cop_before["remaining_expected_cost_ex"].as_f64().unwrap())
        .abs()
            < 1e-9
    );
    assert!(
        server2.state.solved_cache.lock().unwrap().is_some(),
        "RAM cache must be lazily hydrated from P2SC disk cache after restart"
    );

    // 4. Verify `/api/trade/preview` with `frac_filter` ACCEPTS a 4-mod Fractured Rare and REJECTS
    //    corrupted / T1-overshoot / crafted-fractured listings.
    let base_for_mock = base_name_en.clone();
    let mock_router = axum::Router::new()
        .route(
            "/search/poe2/{league}",
            post(|| async {
                axum::Json(json!({
                    "id": "frac4modtest",
                    "total": 4,
                    "result": ["ok-4mod", "bad-corrupt", "bad-t1", "bad-crafted"]
                }))
            }),
        )
        .route(
            "/fetch/{ids}",
            get(move || {
                let b = base_for_mock.clone();
                async move {
                    axum::Json(json!({
                        "result": [
                            {
                                "id": "ok-4mod",
                                "listing": { "price": { "type": "~price", "amount": 2.0, "currency": "divine" } },
                                "item": {
                                    "name": "Good 4-Mod",
                                    "baseType": b,
                                    "ilvl": 82,
                                    "frameType": 2,
                                    "identified": true,
                                    "fractured": true,
                                    "corrupted": false,
                                    "fracturedMods": [format!("{t2_val}% increased Cast Speed")],
                                    "explicitMods": [
                                        "+32 to Intelligence",
                                        "+140 to Maximum Mana",
                                        "65% increased Mana Regeneration Rate"
                                    ]
                                }
                            },
                            {
                                "id": "bad-corrupt",
                                "listing": { "price": { "type": "~price", "amount": 1.0, "currency": "divine" } },
                                "item": {
                                    "name": "Corrupted",
                                    "baseType": b,
                                    "ilvl": 82,
                                    "frameType": 2,
                                    "identified": true,
                                    "fractured": true,
                                    "corrupted": true,
                                    "fracturedMods": [format!("{t2_val}% increased Cast Speed")],
                                    "explicitMods": ["+32 to Intelligence", "+140 to Maximum Mana", "65% increased Mana Regeneration Rate"]
                                }
                            },
                            {
                                "id": "bad-t1",
                                "listing": { "price": { "type": "~price", "amount": 1.0, "currency": "divine" } },
                                "item": {
                                    "name": "T1 Overshoot",
                                    "baseType": b,
                                    "ilvl": 82,
                                    "frameType": 2,
                                    "identified": true,
                                    "fractured": true,
                                    "corrupted": false,
                                    "fracturedMods": [format!("{t1_val}% increased Cast Speed")],
                                    "explicitMods": ["+32 to Intelligence", "+140 to Maximum Mana", "65% increased Mana Regeneration Rate"]
                                }
                            },
                            {
                                "id": "bad-crafted",
                                "listing": { "price": { "type": "~price", "amount": 1.0, "currency": "divine" } },
                                "item": {
                                    "name": "Crafted Frac",
                                    "baseType": b,
                                    "ilvl": 82,
                                    "frameType": 2,
                                    "identified": true,
                                    "fractured": true,
                                    "corrupted": false,
                                    "fracturedMods": [format!("{t2_val}% increased Cast Speed")],
                                    "explicitMods": ["+32 to Intelligence", "+140 to Maximum Mana", "65% increased Mana Regeneration Rate"],
                                    "extended": {
                                        "mods": {
                                            "fractured": [{ "name": "Essence", "tier": "C1", "magnitudes": [{ "hash": "explicit.stat_2891184298", "min": t2_val, "max": t2_val }] }]
                                        },
                                        "hashes": { "fractured": [["explicit.stat_2891184298", [0]]] }
                                    }
                                }
                            }
                        ]
                    }))
                }
            }),
        );
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });

    server2.state.request_shutdown();
    let _ = server2.join_handle.await;

    let app_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let mut app_state =
        poe2_app::AppState::initialize(dir.clone(), "tok3".to_owned(), app_addr.port(), None)
            .unwrap();
    Arc::get_mut(&mut app_state).unwrap().trade2_client = poe2_market::Trade2Client::new(
        poe2_market::RateLimiter::new(Duration::ZERO, Duration::ZERO),
    )
    .unwrap()
    .with_api_base(format!("http://127.0.0.1:{}", mock_addr.port()));
    let app_router = poe2_app::build_router(app_state);
    let app_handle = tokio::spawn(async move {
        let _ = axum::serve(app_listener, app_router).await;
    });

    let preview: Value = client
        .post(format!(
            "http://127.0.0.1:{}/api/trade/preview",
            app_addr.port()
        ))
        .header("X-Session-Token", "tok3")
        .json(&json!({
            "league": "Standard",
            "item_class": "Wand",
            "trade_category": frac_filter["trade_category"],
            "base_name": frac_filter["base_name"],
            "rarity": frac_filter["rarity"],
            "fractured_only": frac_filter["fractured_only"],
            "fractured_mod": frac_filter["fractured_mod"],
            "fractured_min_value": frac_filter["fractured_min_value"],
            "stat_filters": frac_filter["stat_filters"],
            "expected_affixes": frac_filter["expected_affixes"],
            "require_uncorrupted": frac_filter["require_uncorrupted"],
            "max_explicit_mods": frac_filter["max_explicit_mods"],
            "exact_rarity": frac_filter["exact_rarity"],
            "direct_trade_url_supported": frac_filter["direct_trade_url_supported"],
            "min_ilvl": frac_filter["min_ilvl"],
            "max_lots": 6,
            "online_only": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let listings = preview["listings"].as_array().unwrap();
    assert_eq!(
        listings.len(),
        1,
        "only the clean 4-mod Fractured Rare with exact T2 Cast Speed must survive, got {listings:?}"
    );
    assert_eq!(listings[0]["listing_id"], "ok-4mod");

    app_handle.abort();
    mock_handle.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn off_graph_copilot_fallback_preserves_cached_prices_and_flags_invalidated_price_drift() {
    let dir = fresh_temp_dir("copilot_off_graph_cached_prices");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

    // 1. Fetch catalog and solve with baseline prices (remember baseline `divine_to_exalted`).
    let cat: Value = client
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
    let base_id = cat["bases"][0]["base_id"].as_u64().unwrap() as u16;
    let spell_mg = cat["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["primary_stat_id"].as_str() == Some("spell_damage_+%"))
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap() as u16;
    let cast_mg = cat["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["primary_stat_id"].as_str() == Some("base_cast_speed_+%"))
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap() as u16;

    let solve_req = json!({
        "item_class": "Wand",
        "allowed_base_ids": [base_id],
        "ilvl": 82,
        "auto_ilvl": false,
        "auto_base": false,
        "required": [{ "mod_group": spell_mg, "min_tier": 1, "max_tier": 2 }],
        "groups": [],
        "allow_fracturing": false,
        "allow_desecration": false,
        "check_trade_bases": false,
        "max_states": 512,
        "mc_rollouts": 16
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
    let solve_id = solved["solve_id"].as_str().unwrap().to_owned();
    let baseline_div = solved["divine_to_exalted"].as_f64().unwrap();

    // 2. Simulate background same-league price sync with dramatically different prices.
    let mut synced_prices = (*server.state.current_data_snapshot().unwrap().prices).clone();
    synced_prices.divine_to_exalted = baseline_div + 432.0;
    let bumped_div = synced_prices.divine_to_exalted;
    server.state.update_market_prices(synced_prices);
    assert!(
        server.state.solved_cache.lock().unwrap().is_some(),
        "same-league price sync must preserve active SolvedGraphCache"
    );

    // 3. Send an OFF-GRAPH live item (`ilvl: 82`, matching base, carrying a Fractured affix when
    //    `allow_fracturing: false`, so `evaluate_copilot_step_cached` returns `None`) with
    //    matching `cached_solve_id`: fallback rebuild MUST use `cached.data_snapshot`
    //    (`baseline_div`), NOT silently switch to `bumped_div`, and MUST report
    //    `used_current_prices: false`!
    let off_graph_item = json!({
        "rarity": "Rare",
        "base_id": base_id,
        "ilvl": 82,
        "affixes": [
            {
                "mod_group": cast_mg,
                "tier": 2,
                "roll_class": 0,
                "provenance": "Fractured",
                "rolled_value": null,
                "is_crafted": false,
                "special": "None",
                "slot": null
            }
        ],
        "corrupted": false,
        "mirrored": false,
        "astrid_socketed": false,
        "has_open_augment_socket": false,
        "can_add_augment_socket": true
    });
    let off_graph_resp: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": off_graph_item,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        (off_graph_resp["divine_to_exalted"].as_f64().unwrap() - baseline_div).abs() < 1e-9,
        "off-graph fallback with matching cached_solve_id MUST use cached.data_snapshot prices ({baseline_div}), got {}",
        off_graph_resp["divine_to_exalted"]
    );
    assert_eq!(
        off_graph_resp["used_current_prices"].as_bool(),
        Some(false),
        "used_current_prices must be false when cached.data_snapshot was used"
    );

    // 4. Invalidate cache explicitly while prices have drifted -> same `cached_solve_id` now falls
    //    back to live `current_data_snapshot` (`bumped_div`) and sets `used_current_prices: true`!
    server.state.invalidate_solved_cache();
    let invalidated_resp: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": off_graph_item,
            "desecration_choices": [],
            "cached_solve_id": solve_id,
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        (invalidated_resp["divine_to_exalted"].as_f64().unwrap() - bumped_div).abs() < 1e-9,
        "invalidated fallback must use live prices ({bumped_div}), got {}",
        invalidated_resp["divine_to_exalted"]
    );
    assert_eq!(
        invalidated_resp["used_current_prices"].as_bool(),
        Some(true),
        "used_current_prices must be true when cached_solve_id missed/invalidated after price drift"
    );

    // 5. Without `cached_solve_id`, `used_current_prices` stays `false`.
    let no_cache_id_resp: Value = client
        .post(format!("{base}/api/copilot/step"))
        .header("X-Session-Token", &token)
        .json(&json!({
            "solve_request": solve_req,
            "live_item": off_graph_item,
            "desecration_choices": [],
            "strategy_kind": "Cheapest"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        no_cache_id_resp["used_current_prices"].as_bool(),
        Some(false)
    );

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn optional_unlimited_budget_api_contract() {
    let dir = fresh_temp_dir("optional_unlimited_budget");
    let server = start_server(dir.clone(), None).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.addr.port());
    let token = server.token.clone();
    let client = reqwest::Client::new();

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
    let base_id = catalog["bases"][0]["base_id"].as_u64().unwrap();
    let families = catalog["families"].as_array().unwrap();
    let spell_mg = families
        .iter()
        .find(|f| f["primary_stat_id"] == "spell_damage_+%")
        .unwrap()["mod_group"]
        .as_u64()
        .unwrap();

    // 1. Omitted `budget` deserializes as `None` (unlimited) and skips `BudgetSafe`.
    let omitted_req = json!({
        "item_class": "Wand",
        "allowed_base_ids": [base_id],
        "ilvl": 82,
        "auto_ilvl": false,
        "auto_base": false,
        "check_trade_bases": false,
        "allow_fracturing": false,
        "allow_desecration": false,
        "required": [{ "mod_group": spell_mg, "min_tier": 1, "max_tier": 3 }],
        "groups": [],
        "mc_rollouts": 200,
        "max_states": 1000
    });
    let omitted_resp: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&omitted_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let omitted_strategies = omitted_resp["report"]["strategies"].as_array().unwrap();
    assert_ne!(omitted_strategies.len(), 0);
    assert!(
        !omitted_strategies.iter().any(|s| s["kind"] == "BudgetSafe"),
        "omitted budget must not emit BudgetSafe"
    );
    for s in omitted_strategies {
        assert!((s["dp_prob_within_budget"].as_f64().unwrap() - 1.0).abs() < 1e-12);
        assert!((s["monte_carlo"]["prob_within_budget"].as_f64().unwrap() - 1.0).abs() < 1e-12);
    }

    // 2. Explicit `budget: null` also solves cleanly as unlimited without `BudgetSafe`.
    let mut null_req = omitted_req.clone();
    null_req["budget"] = Value::Null;
    let null_resp: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&null_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let null_strategies = null_resp["report"]["strategies"].as_array().unwrap();
    assert!(
        !null_strategies.iter().any(|s| s["kind"] == "BudgetSafe"),
        "budget: null must not emit BudgetSafe"
    );

    // 3. Explicit positive `budget: 25.0` emits `BudgetSafe` and serializes distinctly from `None`.
    let mut capped_req = omitted_req.clone();
    capped_req["budget"] = json!(25.0);
    let capped_resp: Value = client
        .post(format!("{base}/api/solve"))
        .header("X-Session-Token", &token)
        .json(&capped_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let capped_strategies = capped_resp["report"]["strategies"].as_array().unwrap();
    assert!(
        capped_strategies.iter().any(|s| s["kind"] == "BudgetSafe"),
        "explicit positive budget must emit BudgetSafe"
    );
    let parsed_none: poe2_app::catalog_bridge::SolveRequest =
        serde_json::from_value(null_req).unwrap();
    let parsed_some: poe2_app::catalog_bridge::SolveRequest =
        serde_json::from_value(capped_req).unwrap();
    assert_eq!(parsed_none.budget, None);
    assert_eq!(parsed_some.budget, Some(25.0));
    assert_ne!(
        serde_json::to_string(&parsed_none).unwrap(),
        serde_json::to_string(&parsed_some).unwrap()
    );

    // 4. Non-positive explicit budgets (`0.0`, `-5.0`) return `400 Bad Request`.
    for bad in [0.0, -5.0] {
        let mut bad_req = omitted_req.clone();
        bad_req["budget"] = json!(bad);
        let status = client
            .post(format!("{base}/api/solve"))
            .header("X-Session-Token", &token)
            .json(&bad_req)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(
            status,
            reqwest::StatusCode::BAD_REQUEST,
            "budget={bad} must return 400 Bad Request"
        );
    }

    // 5. `/api/simulator/test-strategy` rejects `BudgetSafe` when `budget` is omitted/`null`/`<= 0.0`.
    let mut sim_null_req = omitted_req.clone();
    sim_null_req["budget"] = Value::Null;
    let mut sim_zero_req = omitted_req.clone();
    sim_zero_req["budget"] = json!(0.0);
    for (label, solve_req) in [
        ("omitted", omitted_req.clone()),
        ("null", sim_null_req),
        ("zero", sim_zero_req),
    ] {
        let status = client
            .post(format!("{base}/api/simulator/test-strategy"))
            .header("X-Session-Token", &token)
            .json(&json!({
                "solve_request": solve_req,
                "strategy_kind": "BudgetSafe",
                "mode": "SingleTrace",
                "seed": "42",
                "max_steps_per_run": 200
            }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(
            status,
            reqwest::StatusCode::BAD_REQUEST,
            "/api/simulator/test-strategy BudgetSafe with budget={label} must return 400 Bad Request"
        );
    }

    server.state.request_shutdown();
    let _ = server.join_handle.await;
    let _ = fs::remove_dir_all(&dir);
}
