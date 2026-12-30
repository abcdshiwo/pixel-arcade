use pa_core::titles::build_search_corpus;
use serde::Deserialize;

const RAW_CATALOG: &str = include_str!("../data/arcade-title-catalog.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    key: String,
    title_zh: String,
    title_en: String,
}

const FC_TITLES: &[(&str, &str)] = &[
    ("魂斗罗", "contra_fc"),
    ("超级魂斗罗", "super_c"),
    ("超级马力欧兄弟", "super_mario_bros"),
    ("赤色要塞", "jackal"),
    ("绿色兵团", "rush_n_attack"),
    ("双截龙", "double_dragon"),
    ("双截龙2", "double_dragon_2"),
    ("忍者龙剑传", "ninja_gaiden"),
    ("重装机兵", "metal_max"),
    ("吞食天地", "destiny_of_an_emperor"),
    ("坦克大战", "battle_city"),
    ("松鼠大战", "chip_n_dale"),
    ("洛克人", "mega_man"),
    ("冒险岛", "adventure_island"),
    ("影子传说", "the_legend_of_kage"),
    ("恶魔城", "castlevania"),
    ("热血物语", "river_city_ransom"),
    ("热血足球", "goal_3"),
    ("热血篮球", "nekketsu_dunk"),
    ("炸弹人", "bomberman"),
    ("吃豆人", "pac_man"),
    ("淘金者", "lode_runner"),
    ("马戏团", "circus_charlie"),
    ("打砖块", "arkanoid"),
    ("气球大战", "balloon_fight"),
    ("越野摩托", "excitebike"),
    ("敲冰块", "ice_climber"),
    ("兵蜂", "twinbee"),
    ("沙罗曼蛇", "life_force"),
    ("宇宙巡航机", "gradius"),
    ("雪人兄弟", "snow_bros"),
    ("功夫", "yie_ar_kung_fu"),
    ("成龙踢馆", "kung_fu"),
    ("勇者斗恶龙", "dragon_quest"),
    ("最终幻想", "final_fantasy"),
    ("塞尔达传说", "zelda"),
    ("火焰纹章", "fire_emblem"),
    ("幽游白书", "yu_yu_hakusho"),
    ("七龙珠", "dragon_ball"),
    ("拳皇97", "kof97_fc"),
];

#[test]
fn compare_english_and_pinyin_on_real_656_arcade_plus_40_fc() {
    let rows: Vec<Row> = serde_json::from_str(RAW_CATALOG).unwrap();
    assert_eq!(rows.len(), 656);

    let mut items = Vec::with_capacity(rows.len() + FC_TITLES.len());
    for r in &rows {
        let mut parts = r.key.splitn(2, ':');
        let core = parts.next();
        let set = parts.next().unwrap_or("");
        let corpus = build_search_corpus(&r.title_en, set, core);
        items.push((r.title_zh.clone(), r.title_en.clone(), corpus));
    }
    for (zh, set) in FC_TITLES {
        let corpus = build_search_corpus(zh, set, Some("fceumm"));
        items.push(((*zh).to_string(), (*set).to_string(), corpus));
    }
    assert_eq!(items.len(), 696);

    let english_queries = [
        "war", "king", "street", "fighter", "metal", "slug", "dragon", "man", "star", "super",
        "world", "capcom", "contra", "mario", "final", "magic", "gun", "run", "ace", "pop", "top",
        "pro", "red", "new", "hot", "win", "hdl",
    ];

    println!("\n=== English / Short Query Comparison (656 arcade + 40 FC = 696 games) ===");
    println!(
        "{:<12} {:>6} {:>6} {:>6}  sample_added_titles",
        "query", "base", "pinyin", "added"
    );
    for q in english_queries {
        let base_hits: Vec<_> = items
            .iter()
            .filter(|(_, _, c)| c.base_text.contains(q))
            .collect();
        let py_hits: Vec<_> = items
            .iter()
            .filter(|(_, _, c)| {
                if q.len() == 1 && q.is_ascii() {
                    c.base_text.contains(q)
                } else {
                    c.search_text.contains(q)
                }
            })
            .collect();
        let added: Vec<_> = py_hits
            .iter()
            .filter(|(_, _, c)| !c.base_text.contains(q))
            .collect();

        // Every base hit must remain present (English search recall NEVER degrades)
        assert_eq!(
            py_hits.len(),
            base_hits.len() + added.len(),
            "missing base hits for {q}"
        );

        let sample: Vec<String> = added
            .iter()
            .take(3)
            .map(|(zh, _, _)| zh.chars().take(12).collect())
            .collect();
        println!(
            "{:<12} {:>6} {:>6} {:>6}  {}",
            q,
            base_hits.len(),
            py_hits.len(),
            added.len(),
            sample.join(", ")
        );
        if q == "gun" || q == "pop" || q == "hdl" {
            for (zh, en, c) in &added {
                println!("   + {zh} ({en}) | initials=[{}]", c.initials);
            }
        }
    }

    let pinyin_queries = [
        ("hundouluo", "魂斗罗"),
        ("hdl", "魂斗罗"),
        ("quanhuang97", "拳皇97"),
        ("qh97", "拳皇97"),
        ("jietoubawang", "街头霸王"),
        ("jtbw", "街头霸王"),
        ("sanqiji", "三奇迹"),
        ("sqj", "三奇迹"),
        ("sanguozhi", "三国志"),
        ("sgz", "三国志"),
        ("zhuangjiazhanshi", "装甲战士"),
        ("zjzs", "装甲战士"),
        ("luokeren", "洛克人"),
        ("lkr", "洛克人"),
        ("emocheng", "恶魔城"),
        ("emc", "恶魔城"),
        ("chaojimaliou", "超级马力欧"),
        ("cjmlo", "超级马力欧"),
        ("zhongzhuangjibing", "重装机兵"),
        ("chongzhuangjibing", "重装机兵"),
        ("zzjb", "重装机兵"),
        ("czjb", "重装机兵"),
        ("lvsebingtuan", "绿色兵团"),
        ("lsbt", "绿色兵团"),
    ];

    println!("\n=== Pinyin Query Recall Check ===");
    for (q, must_contain_zh) in pinyin_queries {
        let hits: Vec<_> = items
            .iter()
            .filter(|(_, _, c)| c.search_text.contains(q))
            .collect();
        assert!(
            hits.iter().any(|(zh, _, _)| zh.contains(must_contain_zh)),
            "expected {must_contain_zh} in hits for q={q}, got {hits:?}"
        );
        println!(
            "{:<20} {:>4} hits (contains {})",
            q,
            hits.len(),
            must_contain_zh
        );
        if q == "sqj" {
            for (zh, _, c) in &hits {
                if !zh.contains("三奇迹") {
                    println!("   ~ extra sqj hit: {zh} | initials=[{}]", c.initials);
                }
            }
        }
    }
}
