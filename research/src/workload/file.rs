use std::collections::hash_map::DefaultHasher;
use std::ffi::OsStr;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use super::Key;

/// 1 行 1 整数の ASCII テキストを `Iterator<Item = Key>` として返す。
/// NSDI 同梱 `mydata/zipf/zipf_1.0` 形式。
pub fn from_path(path: impl AsRef<Path>) -> io::Result<impl Iterator<Item = Key>> {
    let file = File::open(path)?;
    Ok(BufReader::new(file).lines().map(|line| {
        line.expect("io error reading trace line")
            .trim()
            .parse::<Key>()
            .expect("trace line is not a u64 key")
    }))
}

/// Twitter cache trace の op 列 (column 5, `get|gets|set|add|replace|cas|
/// append|prepend|delete|incr|decr` 等) を 4 値に粗分類したもの。
/// `twitter_csv_with_op_from_path` が emit する。
///
/// - `Get`: `get`, `gets`. cache lookup のみ、miss でも insert しない。
/// - `Set`: `set`, `add`, `replace`, `cas`, `append`, `prepend`. cache に書き込む。
/// - `Delete`: `delete`. cache から除去 (= invalidate)。
/// - `Other`: 上記以外 (`incr`, `decr`, 不明文字列等)。bench harness 側で
///   保守的に `Get` 相当 (lookup のみ) として扱う想定。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TraceOp {
    Get,
    Set,
    Delete,
    Other,
}

impl TraceOp {
    fn parse(s: &str) -> Self {
        match s {
            "get" | "gets" => TraceOp::Get,
            "set" | "add" | "replace" | "cas" | "append" | "prepend" => TraceOp::Set,
            "delete" => TraceOp::Delete,
            _ => TraceOp::Other,
        }
    }
}

/// Twitter cache trace (OSDI'20, Yang et al.) の CSV 1 本を
/// `Iterator<Item = Key>` として返す。
///
/// フォーマット: `timestamp,anonymized_key,ksize,vsize,client,op,ttl`
/// (Twitter 公式配布のテキスト形式。libCacheSim の oracleGeneral binary とは別物)
///
/// 設計判断:
/// - **CSV crate を入れない**: anonymized_key は base64 風で `,` を含まないため
///   `split(',')` で十分。依存追加のコストに見合わない。
/// - **String key を u64 に hash で潰す** (intern しない): bench harness が
///   `Cache<u64, _>` 前提なので変換は必須。1M unique key 規模で
///   `DefaultHasher` (SipHash-1-3) の衝突確率は ~3e-8 で hit ratio 比較には
///   実害なし。HashMap intern も検討したが (a) trace 2 pass か全 in-memory が
///   要る、(b) 衝突ゼロ保証は本実験で不要、で却下。
/// - **op 列を無視して全行を access として流す**: 現 harness の
///   get-then-insert モデルに合わせる。op を尊重すると harness 側拡張が要り
///   scope が膨らむ。Twitter cluster006/018/019 はいずれも get-dominant
///   (98/96/75%) で、hit ratio の order を見る本目的では十分。
/// - **ストリーミング (`.lines().map`)**: `Vec` に集めず Iterator を返す。
///   bench 側の `take(n).collect()` (`--len N`) がそのまま効くように
///   既存 `from_path` と API を揃える。
pub fn twitter_csv_from_path(path: impl AsRef<Path>) -> io::Result<impl Iterator<Item = Key>> {
    let file = File::open(path)?;
    Ok(BufReader::new(file).lines().map(|line| {
        let line = line.expect("io error reading trace line");
        let key_str = line
            .split(',')
            .nth(1)
            .expect("malformed Twitter CSV row: no key column");
        let mut h = DefaultHasher::new();
        key_str.hash(&mut h);
        h.finish()
    }))
}

/// `twitter_csv_from_path` の op-honoring 版。各行から `(key, TraceOp)` を返す。
/// `--op-mix trace-op` 専用。op 列 (column 5) を [`TraceOp`] に粗分類する。
///
/// - 列インデックスは Yang format (`time,key,ksize,vsize,client,op,ttl`) の `op` = col 5
/// - op 文字列が壊れていれば `TraceOp::Other` に倒す (panic しない)
/// - key の hash 化は `twitter_csv_from_path` と同じ作法 (`DefaultHasher`)
pub fn twitter_csv_with_op_from_path(
    path: impl AsRef<Path>,
) -> io::Result<impl Iterator<Item = (Key, TraceOp)>> {
    let file = File::open(path)?;
    Ok(BufReader::new(file).lines().map(|line| {
        let line = line.expect("io error reading trace line");
        let mut cols = line.split(',');
        let key_str = cols
            .nth(1)
            .expect("malformed Twitter CSV row: no key column");
        // After `nth(1)` the iterator is positioned past col 1; nth(3) advances
        // past ksize/vsize/client and yields col 5 (op).
        let op_str = cols.nth(3).map(str::trim).unwrap_or("");
        let mut h = DefaultHasher::new();
        key_str.hash(&mut h);
        (h.finish(), TraceOp::parse(op_str))
    }))
}

/// libCacheSim 同梱 CSV (`# time, object, size, next_access_vtime` 形式) から
/// object id を `Iterator<Item = u64>` で返す。
///
/// 想定: `external/NSDI24-SIEVE/libCacheSim/data/twitter_cluster52.csv` 等。
/// 各行は `0, 13053225291711363978, 737, 13` のように `, ` 区切り。
///
/// `twitter_csv_from_path` (OSDI'20 Yang 形式) との差:
/// - col 1 が **数値** object id なので String hash を経由せず u64 で直接読む
///   → libCacheSim 側 (cachesim) のキー扱いと対称になる
/// - 先頭の `# ...` コメント行を skip する
/// - `, ` の空白に対応するため `trim()` してからパースする
pub fn libcachesim_csv_from_path(path: impl AsRef<Path>) -> io::Result<impl Iterator<Item = Key>> {
    let file = File::open(path)?;
    Ok(BufReader::new(file).lines().filter_map(|line| {
        let line = line.expect("io error reading trace line");
        if line.starts_with('#') {
            return None;
        }
        let key_str = line
            .split(',')
            .nth(1)
            .expect("malformed libCacheSim CSV row: no object column");
        Some(
            key_str
                .trim()
                .parse::<Key>()
                .expect("libCacheSim CSV object column is not a u64"),
        )
    }))
}

/// Twitter cache trace の CSV から **生 String キー**を `Iterator<Item = String>` で返す。
///
/// `twitter_csv_from_path` の pre-hash 版に対する peer。`senba::Cache<K, V>` のように
/// 任意 `K: Hash + Eq` を取れる実装が出てきたため、String キーをそのままキャッシュに
/// 流して実 workload のキー比較・ハッシュコストを実測するために用意した。
/// op 列を無視する点・ストリーミングで返す点は `twitter_csv_from_path` と同一。
pub fn twitter_csv_from_path_string(
    path: impl AsRef<Path>,
) -> io::Result<impl Iterator<Item = String>> {
    let file = File::open(path)?;
    Ok(BufReader::new(file).lines().map(|line| {
        let line = line.expect("io error reading trace line");
        line.split(',')
            .nth(1)
            .expect("malformed Twitter CSV row: no key column")
            .to_string()
    }))
}

/// ARC paper trace (mokabench 同梱 `external/mokabench/cache-trace/arc/*.lis[.zst]`)
/// を `Iterator<Item = Key>` で返す。
///
/// **出典 / リファレンス実装**: mokabench
/// (<https://github.com/moka-rs/mokabench>) — trace dataset は
/// `cache-trace` submodule (<https://github.com/moka-rs/cache-trace>)、
/// パーサ意味論は mokabench の `src/parser.rs::GenericTraceParser` に準拠。
/// 我々は load generator 本体は流用せず trace 形式だけを拝借し、
/// 既存の `bench` driver にそのまま乗せる方針 (理由は
/// `docs/reports/2026-05-08-mokabench-arc-traces.md` 参照予定)。
///
/// フォーマット: 1 行 `start len ...` または `start` (len 省略時は 1)。
/// `start..start+len` の各整数を 1 アクセスとして展開する。
///
/// 拡張子 `.zst` の場合は zstd で on-the-fly 展開する (`external-traces`
/// feature が必要)。`spc1likeread` のような分割 zst (`.zst.00`, `.zst.01`,
/// ...) はサポートしない (連結が要るため)。LIRS の `*` (NOOP 行) は今のところ
/// スキップしない — ARC trace には現れない。
pub fn arc_from_path(path: impl AsRef<Path>) -> io::Result<Box<dyn Iterator<Item = Key>>> {
    let p = path.as_ref();
    let file = File::open(p)?;
    let reader: Box<dyn Read> = if p.extension() == Some(OsStr::new("zst")) {
        #[cfg(feature = "external-traces")]
        {
            Box::new(zstd::Decoder::new(file)?)
        }
        #[cfg(not(feature = "external-traces"))]
        {
            let _ = file;
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "zstd-compressed ARC trace requires --features external-traces",
            ));
        }
    } else {
        Box::new(file)
    };
    let buf = BufReader::new(reader);
    Ok(Box::new(buf.lines().flat_map(|line| {
        let line = line.expect("io error reading ARC trace line");
        let mut t = line.split_whitespace();
        let start: u64 = t
            .next()
            .expect("ARC trace: empty line")
            .parse()
            .expect("ARC trace: start is not u64");
        let len: u64 = t
            .next()
            .map(|s| s.parse().expect("ARC trace: len is not u64"))
            .unwrap_or(1);
        start..(start + len)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn key_hash(s: &str) -> u64 {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    }

    /// `TraceOp::parse` の分類表が壊れないこと。op 列の文字列 → 4 値分類は
    /// trace-op モード全体の意味論を支配するので、リファクタで黙って壊さない
    /// ように pin する。
    #[test]
    fn trace_op_parse_buckets() {
        assert_eq!(TraceOp::parse("get"), TraceOp::Get);
        assert_eq!(TraceOp::parse("gets"), TraceOp::Get);
        assert_eq!(TraceOp::parse("set"), TraceOp::Set);
        assert_eq!(TraceOp::parse("add"), TraceOp::Set);
        assert_eq!(TraceOp::parse("replace"), TraceOp::Set);
        assert_eq!(TraceOp::parse("cas"), TraceOp::Set);
        assert_eq!(TraceOp::parse("append"), TraceOp::Set);
        assert_eq!(TraceOp::parse("prepend"), TraceOp::Set);
        assert_eq!(TraceOp::parse("delete"), TraceOp::Delete);
        // counter ops / unknown / empty all degrade to Other (caller treats
        // as read-only, never insert).
        assert_eq!(TraceOp::parse("incr"), TraceOp::Other);
        assert_eq!(TraceOp::parse("decr"), TraceOp::Other);
        assert_eq!(TraceOp::parse("unknown_op_v2"), TraceOp::Other);
        assert_eq!(TraceOp::parse(""), TraceOp::Other);
    }

    /// Yang format CSV `time,key,ksize,vsize,client,op,ttl` の **col 5** から
    /// op を正しく拾えること。列インデックスを `nth(1)` → `nth(3)` で進める実装が
    /// ずれていないかの regression guard。
    #[test]
    fn twitter_csv_with_op_extracts_col5_op() {
        let tmp = tempdir();
        let path = tmp.join("yang_sample.csv");
        let mut f = File::create(&path).unwrap();
        writeln!(f, "0,abc,3,8,client_a,get,0").unwrap();
        writeln!(f, "1,xyz,3,12,client_b,set,300").unwrap();
        writeln!(f, "2,abc,3,8,client_a,delete,0").unwrap();
        writeln!(f, "3,wat,3,4,client_c,incr,0").unwrap();
        drop(f);

        let entries: Vec<(Key, TraceOp)> = twitter_csv_with_op_from_path(&path).unwrap().collect();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0], (key_hash("abc"), TraceOp::Get));
        assert_eq!(entries[1], (key_hash("xyz"), TraceOp::Set));
        assert_eq!(entries[2], (key_hash("abc"), TraceOp::Delete));
        assert_eq!(entries[3], (key_hash("wat"), TraceOp::Other));
    }

    /// op 列が欠けている短い行も panic せず、`Other` に倒れること。
    /// (実 trace では起きないが parser の頑健性として)
    #[test]
    fn twitter_csv_with_op_missing_op_column_is_other() {
        let tmp = tempdir();
        let path = tmp.join("yang_truncated.csv");
        let mut f = File::create(&path).unwrap();
        writeln!(f, "0,abc,3,8").unwrap();
        drop(f);

        let entries: Vec<(Key, TraceOp)> = twitter_csv_with_op_from_path(&path).unwrap().collect();
        assert_eq!(entries, vec![(key_hash("abc"), TraceOp::Other)]);
    }

    /// 共有 hash の sanity: pre-hash 版 (`twitter_csv_from_path`) と
    /// op-honoring 版 (`twitter_csv_with_op_from_path`) は同じ key 文字列に対して
    /// 同じ u64 を吐く。oracle / replay の cross-mode 一致のため。
    #[test]
    fn key_hash_matches_pre_hash_parser() {
        let tmp = tempdir();
        let path = tmp.join("yang_match.csv");
        let mut f = File::create(&path).unwrap();
        writeln!(f, "0,my_key,3,8,client_a,get,0").unwrap();
        drop(f);

        let key_no_op: Key = twitter_csv_from_path(&path).unwrap().next().unwrap();
        let (key_with_op, _): (Key, TraceOp) = twitter_csv_with_op_from_path(&path)
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(key_no_op, key_with_op);
    }

    /// `std::env::temp_dir()` の下に process+nanos で uniqueness を取った
    /// 一時 dir を作る。`tempfile` crate を test-only dep に追加しないための
    /// 自前ヘルパ。test 終了後の cleanup は OS 任せ (`/tmp` の typical lifecycle で
    /// 問題にならない)。
    fn tempdir() -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "senba-trace-op-test-{}-{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
