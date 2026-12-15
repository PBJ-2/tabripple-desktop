//! 응답 본문 읽기: 압축 해제와 크기 제한. 근거: RFC 9110 8.4(Content-Encoding), RFC 1952(gzip), RFC 1950(zlib), RFC 1951(deflate),
//! RFC 7932(brotli), `flate2`·`brotli` 크레이트 공개 문서. 확인일 2026-11-17.
//!
//! 선언된 `Content-Length`만 믿지 않는다. 풀린 바이트가 실제로 한도를 넘으면 그 자리에서 끊는다(압축 폭탄이 메모리를 채우기 전에).
//! 합계 상한은 `ByteBudget`이 여러 응답에 걸쳐 원자적으로 지킨다.
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 여러 응답이 함께 쓰는 바이트 예산. 동시에 여러 응답이 와도 합계가 상한을 넘지 않는다(비교-교환으로 차감).
#[derive(Debug)]
pub struct ByteBudget {
    remaining: AtomicU64,
}

impl ByteBudget {
    pub fn new(total: u64) -> Arc<ByteBudget> {
        Arc::new(ByteBudget { remaining: AtomicU64::new(total) })
    }

    /// `n`바이트를 차감한다. 남은 것이 모자라면 아무것도 차감하지 않고 `false`.
    pub fn take(&self, n: u64) -> bool {
        let mut cur = self.remaining.load(Ordering::SeqCst);
        loop {
            if n > cur {
                return false;
            }
            match self.remaining.compare_exchange_weak(cur, cur - n, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(now) => cur = now,
            }
        }
    }

    /// 쓰지 못한 바이트를 되돌린다(실패한 응답이 가져간 몫).
    pub fn give_back(&self, n: u64) {
        self.remaining.fetch_add(n, Ordering::SeqCst);
    }

    pub fn remaining(&self) -> u64 {
        self.remaining.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    /// 응답 하나의 한도 또는 합계 예산을 넘었다.
    TooLarge,
    /// 압축을 풀 수 없다(깨졌다).
    Decode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Gzip,
    Deflate,
    Brotli,
}

/// 겹쳐 적용할 수 있는 압축 방식의 최대 개수(`identity` 제외). 브라우저도 몇 겹만 받는다.
/// 수천 겹을 받아 주면 풀이 장치가 그만큼 중첩되어, 끝내거나 버릴 때 재귀가 스택을 넘겨 부모 프로세스가 죽는다.
pub const MAX_CODINGS: usize = 4;

/// `Content-Encoding` 값(쉼표 목록). `identity`는 건너뛴다. 모르는 방식이거나 `MAX_CODINGS`를 넘으면 오류(잘못 풀린 바이트를 본문으로 넘기지 않는다).
pub fn parse_encodings(value: &str) -> Result<Vec<Encoding>, String> {
    let mut out = Vec::new();
    for item in value.split(',') {
        match item.trim().to_ascii_lowercase().as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => out.push(Encoding::Gzip),
            "deflate" => out.push(Encoding::Deflate),
            "br" => out.push(Encoding::Brotli),
            other => return Err(format!("unsupported content-encoding {:?}", other.chars().take(32).collect::<String>())),
        }
        if out.len() > MAX_CODINGS {
            return Err(format!("too many content-encodings (more than {MAX_CODINGS})"));
        }
    }
    Ok(out)
}

/// 쓰기 사슬의 한 단. 끝낼 때 오류를 돌려줄 수 있다(잘린 압축 본문을 성공으로 넘기지 않기 위해).
trait Stage: Write + Send {
    /// 남은 출력을 안쪽 단으로 내보내고 스트림이 온전히 끝났는지 확인한 뒤 안쪽 단도 닫는다.
    fn close(self: Box<Self>) -> io::Result<()>;
}

/// 이 응답이 공유 예산에서 차감한 바이트. 응답이 끝까지 성공하지 못하면(`finish`가 해제하지 않은 채 버려지면) 되돌려 놓는다.
/// 실패한 응답이 예산을 먹어 치워 다른 정상 응답을 굶기지 않게 한다.
struct Charged {
    budget: Option<Arc<ByteBudget>>,
    taken: Arc<AtomicU64>,
    armed: bool,
}

impl Drop for Charged {
    fn drop(&mut self) {
        if let (true, Some(b)) = (self.armed, &self.budget) {
            b.give_back(self.taken.load(Ordering::SeqCst));
        }
    }
}

/// 풀린 바이트를 모으는 끝점. 응답 하나의 한도와 공유 예산을 함께 지킨다.
struct Sink {
    buf: Arc<Mutex<Vec<u8>>>,
    limit: usize,
    budget: Option<Arc<ByteBudget>>,
    taken: Arc<AtomicU64>,
    exceeded: Arc<AtomicBool>,
}

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut buf = self.buf.lock().map_err(|_| io::Error::other("poisoned"))?;
        // 한도를 먼저 본다: 이 응답이 어차피 실패한다면 공유 예산을 쓰지 않는다
        let over = buf.len().saturating_add(data.len()) > self.limit || self.budget.as_ref().is_some_and(|b| !b.take(data.len() as u64));
        if over {
            self.exceeded.store(true, Ordering::SeqCst);
            return Err(io::Error::other("body limit"));
        }
        self.taken.fetch_add(data.len() as u64, Ordering::SeqCst);
        buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stage for Sink {
    fn close(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

/// gzip: 머리글·꼬리(CRC·길이)가 모두 와야 끝난다. 잘렸으면 `finish`가 오류를 돌려준다.
impl Stage for flate2::write::GzDecoder<Box<dyn Stage>> {
    fn close(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.close()
    }
}

impl Stage for flate2::write::ZlibDecoder<Box<dyn Stage>> {
    fn close(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.close()
    }
}

impl Stage for flate2::write::DeflateDecoder<Box<dyn Stage>> {
    fn close(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.close()
    }
}

/// brotli: 스트림 끝 표시가 오기 전에 입력이 끝나면 `into_inner`(안에서 `close`)가 실패한다.
impl Stage for brotli::DecompressorWriter<Box<dyn Stage>> {
    fn close(self: Box<Self>) -> io::Result<()> {
        match (*self).into_inner() {
            Ok(inner) => inner.close(),
            Err(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "truncated or corrupt brotli stream")),
        }
    }
}

/// `deflate`는 표준상 zlib 형식이지만 원시 deflate를 보내는 서버가 있다. 첫 두 바이트(RFC 1950의 CMF·FLG)로 가려 읽는다.
struct DeflateAuto {
    sink: Option<Box<dyn Stage>>,
    head: Vec<u8>,
    inner: Option<Box<dyn Stage>>,
}

impl Stage for DeflateAuto {
    fn close(self: Box<Self>) -> io::Result<()> {
        let mut me = *self;
        if me.inner.is_none() && !me.head.is_empty() {
            me.start()?;
        }
        match me.inner.take() {
            Some(inner) => inner.close(),
            None => Ok(()),
        }
    }
}

impl DeflateAuto {
    fn start(&mut self) -> io::Result<()> {
        let Some(sink) = self.sink.take() else { return Ok(()) };
        let h = &self.head;
        let zlib = h.len() >= 2 && h[0] & 0x0f == 8 && (((h[0] as u16) << 8) | h[1] as u16) % 31 == 0;
        let mut inner: Box<dyn Stage> = if zlib { Box::new(flate2::write::ZlibDecoder::new(sink)) } else { Box::new(flate2::write::DeflateDecoder::new(sink)) };
        inner.write_all(&std::mem::take(&mut self.head))?;
        self.inner = Some(inner);
        Ok(())
    }
}

impl Write for DeflateAuto {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.inner.is_none() {
            self.head.extend_from_slice(data);
            if self.head.len() < 2 {
                return Ok(data.len());
            }
            self.start()?;
            return Ok(data.len());
        }
        match self.inner.as_mut() {
            Some(w) => w.write(data),
            None => Ok(data.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.inner.is_none() && !self.head.is_empty() {
            self.start()?;
        }
        match self.inner.as_mut() {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }
}

/// 본문 조각을 받아 풀고 한도를 지키는 수집기.
pub struct BodyCollector {
    writer: Box<dyn Stage>,
    out: Arc<Mutex<Vec<u8>>>,
    exceeded: Arc<AtomicBool>,
    /// 풀기 전(전송된) 바이트 상한. 풀린 양이 한도 안이어도 끝없는 빈 압축 블록이 시간을 쓰지 못하게 한다.
    raw_cap: usize,
    raw: usize,
    charged: Charged,
}

impl BodyCollector {
    pub fn new(encodings: &[Encoding], limit: usize, budget: Option<Arc<ByteBudget>>) -> BodyCollector {
        let out = Arc::new(Mutex::new(Vec::new()));
        let exceeded = Arc::new(AtomicBool::new(false));
        let taken = Arc::new(AtomicU64::new(0));
        let charged = Charged { budget: budget.clone(), taken: taken.clone(), armed: true };
        let mut writer: Box<dyn Stage> = Box::new(Sink { buf: out.clone(), limit, budget, taken, exceeded: exceeded.clone() });
        // 서버가 먼저 적용한 방식이 목록의 앞쪽이다. 연결에서 오는 바이트는 마지막 방식부터 풀어야 하므로 앞쪽부터 감싼다
        for enc in encodings {
            writer = match enc {
                Encoding::Gzip => Box::new(flate2::write::GzDecoder::new(writer)),
                Encoding::Deflate => Box::new(DeflateAuto { sink: Some(writer), head: Vec::new(), inner: None }),
                Encoding::Brotli => Box::new(brotli::DecompressorWriter::new(writer, 8192)),
            };
        }
        BodyCollector { writer, out, exceeded, raw_cap: limit.saturating_add(1024 * 1024), raw: 0, charged }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), BodyError> {
        self.raw = self.raw.saturating_add(chunk.len());
        if self.raw > self.raw_cap {
            return Err(BodyError::TooLarge);
        }
        self.writer.write_all(chunk).map_err(|_| self.error())
    }

    fn error(&self) -> BodyError {
        if self.exceeded.load(Ordering::SeqCst) {
            BodyError::TooLarge
        } else {
            BodyError::Decode
        }
    }

    /// 끝: 남은 출력을 내보내고 풀린 본문을 돌려준다.
    pub fn finish(mut self) -> Result<Vec<u8>, BodyError> {
        self.writer.flush().map_err(|_| self.error())?;
        // 디코더를 닫아 마지막 블록까지 내보낸다. 스트림이 온전히 끝나지 않았으면(잘린 gzip·brotli) 이미 받은 본문까지만 인정하지 않고 오류로 본다.
        // 받은 바이트가 하나도 없으면(HEAD·304처럼 본문이 비어 있는 응답) 풀 것이 없으니 끝맺음을 따지지 않는다
        let closed = if self.raw == 0 { Ok(()) } else { self.writer.close() };
        if self.exceeded.load(Ordering::SeqCst) {
            return Err(BodyError::TooLarge);
        }
        closed.map_err(|_| BodyError::Decode)?;
        let mut out = self.out.lock().map_err(|_| BodyError::Decode)?;
        // 끝까지 성공했다: 차감한 몫은 이 응답이 쓴 것이다
        self.charged.armed = false;
        Ok(std::mem::take(&mut out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(enc: &[Encoding], chunks: &[&[u8]], limit: usize) -> Result<Vec<u8>, BodyError> {
        let mut c = BodyCollector::new(enc, limit, None);
        for ch in chunks {
            c.push(ch)?;
        }
        c.finish()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn brotli_enc(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            w.write_all(data).unwrap();
        }
        out
    }

    #[test]
    fn every_supported_encoding_round_trips_in_small_chunks() {
        let text: Vec<u8> = "한글과 English 본문 ".repeat(500).into_bytes();
        for (name, enc, body) in [
            ("gzip", vec![Encoding::Gzip], gzip(&text)),
            ("zlib deflate", vec![Encoding::Deflate], zlib(&text)),
            ("raw deflate", vec![Encoding::Deflate], raw_deflate(&text)),
            ("brotli", vec![Encoding::Brotli], brotli_enc(&text)),
            ("identity", vec![], text.clone()),
            ("gzip then brotli", vec![Encoding::Gzip, Encoding::Brotli], brotli_enc(&gzip(&text))),
        ] {
            let chunks: Vec<&[u8]> = body.chunks(7).collect();
            assert_eq!(collect(&enc, &chunks, 1 << 20).unwrap(), text, "{name}");
        }
    }

    #[test]
    fn a_compression_bomb_is_cut_at_the_limit() {
        let bomb = gzip(&vec![0u8; 50 * 1024 * 1024]);
        assert!(bomb.len() < 100 * 1024, "the bomb is tiny on the wire ({})", bomb.len());
        assert_eq!(collect(&[Encoding::Gzip], &[&bomb], 1024 * 1024), Err(BodyError::TooLarge));
        assert_eq!(collect(&[], &[&vec![1u8; 2000]], 1999), Err(BodyError::TooLarge));
        assert!(collect(&[], &[&vec![1u8; 2000]], 2000).is_ok());
        // 풀기 전 바이트에도 상한이 있다
        let mut c = BodyCollector::new(&[], 10, None);
        assert_eq!(c.push(&vec![0u8; 2 * 1024 * 1024]), Err(BodyError::TooLarge));
    }

    #[test]
    fn corrupt_streams_are_errors_not_empty_successes() {
        assert_eq!(collect(&[Encoding::Gzip], &[b"this is not gzip at all"], 1 << 20), Err(BodyError::Decode));
        assert_eq!(collect(&[Encoding::Brotli], &[&[0xffu8; 64]], 1 << 20), Err(BodyError::Decode));
    }

    #[test]
    fn the_shared_budget_is_charged_atomically() {
        let b = ByteBudget::new(100);
        assert!(b.take(60) && !b.take(60) && b.take(40) && !b.take(1));
        assert_eq!(b.remaining(), 0);
        // 여러 스레드가 동시에 차감해도 합계는 상한을 넘지 않는다
        let b = ByteBudget::new(10_000);
        let taken: u64 = (0..16)
            .map(|_| {
                let b = b.clone();
                std::thread::spawn(move || (0..1000).filter(|_| b.take(3)).count() as u64 * 3)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .sum();
        assert_eq!(taken + b.remaining(), 10_000);
        assert!(taken <= 10_000 && b.remaining() < 3);
    }

    #[test]
    fn a_response_that_would_blow_the_budget_does_not_spend_it() {
        let b = ByteBudget::new(500);
        let mut c = BodyCollector::new(&[], 100, Some(b.clone()));
        assert_eq!(c.push(&[0u8; 200]), Err(BodyError::TooLarge), "over its own limit");
        assert_eq!(b.remaining(), 500);
        let mut c = BodyCollector::new(&[], 1000, Some(b.clone()));
        assert!(c.push(&[0u8; 400]).is_ok());
        assert_eq!(b.remaining(), 100);
        assert_eq!(c.push(&[0u8; 200]), Err(BodyError::TooLarge), "the shared budget is short");
        assert_eq!(b.remaining(), 100);
        // 실패한 응답이 가져간 몫은 버려질 때 돌아온다
        drop(c);
        assert_eq!(b.remaining(), 500);
        // 성공한 응답의 몫은 돌아오지 않는다
        let mut c = BodyCollector::new(&[], 1000, Some(b.clone()));
        c.push(&[0u8; 300]).unwrap();
        assert_eq!(c.finish().unwrap().len(), 300);
        assert_eq!(b.remaining(), 200);
    }

    #[test]
    fn content_encoding_values() {
        assert_eq!(parse_encodings("gzip").unwrap(), [Encoding::Gzip]);
        assert_eq!(parse_encodings("GZip, br").unwrap(), [Encoding::Gzip, Encoding::Brotli]);
        assert_eq!(parse_encodings("identity").unwrap(), []);
        assert_eq!(parse_encodings("x-gzip").unwrap(), [Encoding::Gzip]);
        assert!(parse_encodings("zstd").is_err() && parse_encodings("gzip, compress").is_err());
    }

    #[test]
    fn the_number_of_stacked_codings_is_capped() {
        // 네 겹까지는 받는다(identity는 세지 않는다)
        assert_eq!(parse_encodings("gzip, identity, deflate, br, gzip").unwrap().len(), MAX_CODINGS);
        assert!(parse_encodings("gzip, gzip, gzip, gzip, gzip").is_err());
        // 수천 겹은 만들기 전에 거절한다(풀이 장치가 재귀로 중첩되어 스택이 넘치던 경우)
        let bomb = "deflate,".repeat(32768);
        assert!(parse_encodings(&bomb).unwrap_err().contains("too many"));
        assert!(parse_encodings(&format!("{}gzip", "identity,".repeat(100_000))).is_ok(), "identity does not count");
    }

    #[test]
    fn truncated_gzip_and_brotli_bodies_are_rejected() {
        let text: Vec<u8> = "잘리면 안 되는 본문 ".repeat(300).into_bytes();
        let gz = gzip(&text);
        // 꼬리(CRC·길이 8바이트)가 없다
        assert_eq!(collect(&[Encoding::Gzip], &[&gz[..gz.len() - 8]], 1 << 20), Err(BodyError::Decode), "gzip without its trailer");
        assert_eq!(collect(&[Encoding::Gzip], &[&gz[..gz.len() / 2]], 1 << 20), Err(BodyError::Decode), "gzip cut in the middle");
        assert_eq!(collect(&[Encoding::Gzip], &[&gz[..4]], 1 << 20), Err(BodyError::Decode), "gzip cut inside the header");
        assert_eq!(collect(&[Encoding::Gzip], &[&gz], 1 << 20).unwrap(), text);
        let br = brotli_enc(&text);
        assert_eq!(collect(&[Encoding::Brotli], &[&br[..br.len() - 2]], 1 << 20), Err(BodyError::Decode), "brotli without its last bytes");
        assert_eq!(collect(&[Encoding::Brotli], &[&br[..br.len() / 2]], 1 << 20), Err(BodyError::Decode), "brotli cut in the middle");
        assert_eq!(collect(&[Encoding::Brotli], &[&br], 1 << 20).unwrap(), text);
        // 안쪽 단이 잘린 겹압축도 마찬가지다
        let both = brotli_enc(&gz[..gz.len() - 8]);
        assert_eq!(collect(&[Encoding::Gzip, Encoding::Brotli], &[&both], 1 << 20), Err(BodyError::Decode), "inner gzip truncated");
        // 잘린 본문이 공유 예산을 가져가지 않는다
        let b = ByteBudget::new(1 << 20);
        let mut c = BodyCollector::new(&[Encoding::Gzip], 1 << 20, Some(b.clone()));
        c.push(&gz[..gz.len() - 8]).unwrap();
        assert!(c.finish().is_err());
        assert_eq!(b.remaining(), 1 << 20);
    }

    #[test]
    fn an_empty_body_with_a_content_encoding_is_not_an_error() {
        // HEAD·304·204는 본문이 비어 있어도 Content-Encoding을 달고 온다
        for enc in [Encoding::Gzip, Encoding::Deflate, Encoding::Brotli] {
            assert_eq!(collect(&[enc], &[], 1 << 20).unwrap(), Vec::<u8>::new(), "{enc:?}");
        }
    }
}
