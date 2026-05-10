# Bindery 設計書

**プロジェクト名**: Bindery
**バージョン**: 0.2 (Draft)
**対象**: 英語横書きスキャン書籍 → リフロー型 EPUB 3 変換

---

## 1. 概要

スキャンされた書籍 PDF を入力として、OCR を経てリフロー型 EPUB を生成するデスクトップツール。本書は実装に先立ち、システム全体のアーキテクチャ、中間表現、各段階の責務、およびクレート構成を定める。

名称の "Bindery" は製本所を意味する。物理的に綴じられた書籍を機械的に分解し、論理的な構造として再び綴じ直す——本ツールが行う処理を、書籍を扱う伝統的な作業空間の名で表現したものである。

中核となる設計判断は以下の二点である。

1. **レイアウトファースト**: OCR より先にページ版面の構造を解析し、領域にタグを付ける。OCR は領域単位で行い、構造情報を保持したままテキストを取り出す
2. **三段階パイプライン**: 各段階の中間生成物を JSON で永続化し、独立にデバッグ・再実行可能とする

## 2. 目的とスコープ

### 2.1 目的

英語横書きのスキャン書籍 PDF から、検索・選択・フォントサイズ調整に対応するリフロー型 EPUB 3 を生成する。出力品質の目標は、Project Gutenberg や Standard Ebooks の手動制作物には及ばないものの、市販電子書籍リーダー(Kindle, Apple Books, Calibre)で違和感なく読める水準とする。

### 2.2 スコープ内

- 英語横書き書籍のスキャン PDF 入力
- 単段組および 2 段組の本文レイアウト
- 章・節・段落の論理構造化
- 図版の抽出とキャプションの紐付け
- ヘッダー・フッター・ページ番号の除去
- ハイフネーション解消、スマートクォート変換
- リフロー型 EPUB 3.2 出力

### 2.3 スコープ外(初期バージョン)

- 縦書き、CJK 言語(将来拡張として設計上は受け入れる)
- 表(table)の構造化抽出。最初は画像として保持
- 数式の構造化(MathML)。最初はテキストまたは画像として処理
- 索引、参考文献の構造化
- 脚注の本格的なリンク生成(検出はする)
- カバー画像の自動生成

### 2.4 非目標

- リアルタイム処理。1 冊あたり数十分の処理時間を許容する
- 完全自動化。最終調整に人手の補正フックを残すことを設計上織り込む
- クラウド OCR 必須化。ローカル完結を基本とする

## 3. 用語定義

| 用語 | 定義 |
|------|------|
| Page | PDF の 1 ページ。ラスタ画像に変換された形で扱う |
| Region | ページ内の矩形領域。タグ(本文・見出し・図版など)を持つ |
| Reading Order | ページ内の Region を読む順序。多段組や図版混入時に重要 |
| Element | 論理書籍構造上の最小単位(段落、見出し、図版、キャプション) |
| Manuscript | ページ境界を越えて再構築された論理書籍構造 |
| IR (Intermediate Representation) | 段階間で受け渡される中間表現。本ツールでは JSON |

## 4. システム構成

### 4.1 全体パイプライン

```
┌──────────┐    ┌────────────┐    ┌──────────────┐    ┌──────────┐
│   PDF    │───▶│  Stage 1   │───▶│   Stage 2    │───▶│ Stage 3  │───▶ EPUB
└──────────┘    │  Layout    │    │  Tagged OCR  │    │  EPUB    │
                │  Analysis  │    │              │    │  Builder │
                └────────────┘    └──────────────┘    └──────────┘
                      │                  │                  │
                      ▼                  ▼                  ▼
                 layout.json       extracted.json       output.epub
                  + pages/          + figures/
```

各段階は **入力 IR を読み、出力 IR を書く** 純粋なバッチ処理として実装する。中間 IR はファイルシステム上に残り、後段の再実行のみで反復改良できる。

### 4.2 設計原則

**段階の独立性**: 各 Stage は他 Stage の内部実装に依存しない。共有するのは IR の型定義のみ。

**抽象化境界**: OCR エンジンとレイアウト解析器はトレイト経由でアクセスし、実装を差し替え可能とする。Tesseract が初期実装、将来的に PaddleOCR、クラウド API、ONNX レイアウトモデル等へ差し替えうる。

**観測可能性**: すべての中間 IR は人間可読な JSON とし、付随する可視化ツール(領域オーバーレイ画像)を提供する。失敗の原因がどの Stage にあるかが目視で切り分け可能であること。

**冪等性**: 同じ入力からは同じ出力。OCR エンジンの非決定性を除き、Stage 自体に乱数性を持たない。

**段階的劣化**: 一部の Region でレイアウト解析や OCR が失敗しても、パイプライン全体は止まらず、該当箇所を欠損または画像保持として処理を続行する。

## 5. 中間表現(IR)

すべての IR は Rust の型に `serde::Serialize` / `serde::Deserialize` を derive して実装する。本節では概念スキーマを示す。

### 5.1 LayoutDocument(Stage 1 出力)

```rust
struct LayoutDocument {
    source_pdf: PathBuf,
    metadata: SourceMetadata,
    pages: Vec<LayoutPage>,
}

struct LayoutPage {
    page_num: u32,
    image_path: PathBuf,        // PNG 化されたページ画像
    width_px: u32,
    height_px: u32,
    dpi: u32,
    regions: Vec<Region>,
    reading_order: Vec<RegionId>,  // 本文として読むべき順序
}

struct Region {
    id: RegionId,                  // 例: "p001-r03"
    region_type: RegionType,
    bbox: BBox,                    // [x_min, y_min, x_max, y_max] (px)
    confidence: f32,               // 解析器の信頼度 0.0..=1.0
    metadata: RegionMetadata,      // タイプ別の追加情報
}

enum RegionType {
    Heading { level_hint: u8 },    // 1=章, 2=節, 3=項
    Paragraph,
    Figure,                        // 画像領域
    Caption { belongs_to: Option<RegionId> },
    Table,
    Footnote,
    Header,                        // ページ柱(running head)
    Footer,
    PageNumber,
    Unknown,
}

struct BBox {
    x_min: u32, y_min: u32,
    x_max: u32, y_max: u32,
}
```

`reading_order` には **本文として読むべき Region のみ** が並ぶ。`Header` / `Footer` / `PageNumber` はこの段階で除外され、Stage 2 でテキスト化されることもない。

### 5.2 ExtractedDocument(Stage 2 出力)

```rust
struct ExtractedDocument {
    metadata: SourceMetadata,
    pages: Vec<ExtractedPage>,
    figures: Vec<FigureAsset>,
}

struct ExtractedPage {
    page_num: u32,
    elements: Vec<Element>,        // reading_order 順
}

enum Element {
    Heading {
        level_hint: u8,
        text: String,
        source_region: RegionId,
    },
    Paragraph {
        text: String,              // 物理行は結合済み、ハイフネーション解消済み
        source_region: RegionId,
        ends_mid_sentence: bool,   // ページまたぎ判定用
    },
    FigureRef {
        asset_id: FigureAssetId,
        source_region: RegionId,
    },
    Caption {
        text: String,
        belongs_to: Option<FigureAssetId>,
        source_region: RegionId,
    },
    Footnote {
        marker: String,            // "1", "*", etc.
        text: String,
        source_region: RegionId,
    },
}

struct FigureAsset {
    id: FigureAssetId,
    file_path: PathBuf,            // 切り出された画像
    original_bbox: BBox,
    page_num: u32,
}
```

### 5.3 Manuscript(Stage 3 内部表現)

Stage 3 は ExtractedDocument を読み、章構造を組み立てる。Manuscript は中間ファイルには出さず、Stage 3 内部の構造体として扱う(必要に応じて `--dump-manuscript` で出力可能)。

```rust
struct Manuscript {
    metadata: BookMetadata,
    chapters: Vec<Chapter>,
    figures: Vec<FigureAsset>,
}

struct Chapter {
    title: String,
    level: u8,
    elements: Vec<ChapterElement>, // ページまたぎ段落結合済み
}

enum ChapterElement {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Figure { asset_id: FigureAssetId, caption: Option<String> },
    Footnote { marker: String, text: String },
}
```

## 6. Stage 1: レイアウト解析

### 6.1 入出力

- **入力**: PDF ファイルパス、設定(DPI、解析器選択)
- **出力**: `layout.json` + `pages/p{NNN}.png`(各ページの画像)

### 6.2 処理フロー

1. `pdfium-render` で PDF を開き、各ページを指定 DPI(既定 300)で PNG にラスタライズする
2. PDF 埋め込みオブジェクトのうち、画像オブジェクトをページごとに抽出して保持する(後段の図版品質向上に使用)
3. `LayoutAnalyzer` トレイト実装に各ページ画像を渡し、`Vec<Region>` を得る
4. ヘッダー・フッター検出を全ページ横断で実行する(後述)
5. 各ページについて、本文領域から `reading_order` を計算する
6. `layout.json` を書き出す

### 6.3 LayoutAnalyzer トレイト

```rust
trait LayoutAnalyzer {
    fn analyze(&self, page_image: &DynamicImage) -> Result<Vec<Region>>;
}
```

初期実装:

**`TesseractLayoutAnalyzer`**: Tesseract に hOCR 出力を要求し、`ocr_carea` および `ocr_par` 要素から Region を構築する。OCR テキスト自体はこの段階では破棄する(Stage 2 で領域単位で再 OCR する)。タグ付けは以下のヒューリスティクスで行う。

- フォントサイズ(bbox 高さ)分布の上位 10〜15% を `Heading` 候補とする
- テキストを含まない大面積の矩形領域を `Figure` 候補とする(連結成分解析)
- ページ最上部・最下部の単独行を `Header` / `Footer` 候補とする

将来実装:

**`OnnxLayoutAnalyzer`**: PubLayNet または DocLayNet で学習された YOLO 系モデルを ONNX 化したものを `ort` クレート経由で実行する。Tesseract より高い分類精度が期待できる。

**`ManualLayoutAnalyzer`**: GUI で人間が修正したレイアウトを読み込む(将来の Tauri GUI 用)。

### 6.4 領域タイプの判定優先順位

複数の判定基準が競合した場合の優先順位を以下に固定する。

1. ページ番号位置の単独短文 → `PageNumber`
2. ページ最上部/最下部の繰り返しテキスト → `Header` / `Footer`
3. テキストを含まない大矩形 → `Figure`
4. `Figure` の直下または直右にある短文 → `Caption`
5. フォントサイズが本文の 1.3 倍以上 → `Heading`
6. ページ末尾の小フォント領域 → `Footnote`
7. その他 → `Paragraph`

判定の信頼度を `Region::confidence` に記録し、低信頼度の Region は GUI での確認候補としてマーキングできるようにする。

### 6.5 ヘッダー・フッター検出

ページ単位の判定だけでは誤検出が出やすいため、全ページ横断で以下を行う。

- 全ページの最上部・最下部 N px(N=ページ高の 8% 程度)に出現するテキストを集計
- 同一または類似(編集距離)のテキストが過半のページで同じ y 座標帯に出現する場合、それらを `Header` または `Footer` に再分類
- ページ番号は数字単独または "Page N" パターンで `PageNumber` に再分類

### 6.6 読み順決定

単段組: y 座標昇順、同 y では x 昇順で並べる。

2 段組: ページの x 中央付近に Region 境界が集中する場合に多段組と判定。左カラムの Region(x_max < ページ中央)を y 昇順で並べた後、右カラムを同様に並べる。`Figure` がカラムをまたぐ場合は、上端 y 座標で挿入位置を決める。

3 段以上は初期版では未対応とし、検出時は警告して単段組として処理する。

## 7. Stage 2: タグ付き OCR

### 7.1 入出力

- **入力**: `layout.json` + ページ画像
- **出力**: `extracted.json` + `figures/`(切り出された図版画像)

### 7.2 処理フロー

`LayoutDocument` の各ページについて、`reading_order` 順に Region を処理する。

1. Region の `region_type` に応じて処理を分岐
2. `Figure` 領域: 画像を切り出して `figures/` に保存し、`FigureAsset` として登録。`FigureRef` Element を生成
3. テキスト系 Region: 領域画像を切り出し、タイプに応じた OCR 設定で `OcrEngine` に渡す
4. OCR 結果に対してタイプ別の後処理を適用
5. Element を構築し、`ExtractedPage::elements` に追加

### 7.3 OcrEngine トレイト

```rust
trait OcrEngine {
    fn recognize(
        &self,
        region_image: &DynamicImage,
        hints: OcrHints,
    ) -> Result<OcrResult>;
}

struct OcrHints {
    region_type: RegionType,
    language: Language,            // Language::English
    psm: PageSegmentationMode,     // Tesseract PSM
}

struct OcrResult {
    text: String,
    word_confidences: Vec<f32>,
    mean_confidence: f32,
}
```

### 7.4 領域タイプ別の OCR 設定

| Region Type | Tesseract PSM | 後処理の重点 |
|-------------|---------------|--------------|
| Heading     | 7 (single line) | 見出しパターン照合、タイトルケース正規化 |
| Paragraph   | 6 (uniform block) | ハイフネーション解消、行結合、誤認識辞書補正 |
| Caption     | 6 | "Figure N:" / "Fig. N." パターン抽出 |
| Footnote    | 6 | マーカー抽出("1", "*", "†") |
| Table       | 6 | 初期版は raw text 保持、構造化は将来 |

### 7.5 テキスト後処理

#### 7.5.1 ハイフネーション解消

物理行末に `-` があり、次行頭が小文字で始まる場合に結合候補とする。ただし複合語の正当なハイフン(`well-known`, `state-of-the-art`)を保持する必要がある。

判定ロジック:

1. 行末 `-` を除いた語と次行頭の語を結合した候補語 W を作る
2. 英語辞書(SCOWL ベース、組み込み)で W がヒットすれば結合(ハイフン除去)
3. ヒットしない場合は、結合語と分離形(ハイフン保持)の頻度を比較
4. 判定不能な場合はハイフンを残す保守的な選択をする

#### 7.5.2 段落内行結合

物理行を以下の規則で論理段落にまとめる。

- 行末ピリオド/疑問符/感嘆符 + 次行頭が大文字 + 直前行に対して左インデントが顕著 → 段落区切り
- それ以外 → 同段落として空白で結合
- ハイフネーション解消は結合より先に行う

#### 7.5.3 OCR 誤認識辞書補正

頻出誤認識(`rn` → `m`、`l` ↔ `1`、`O` ↔ `0`、`cl` → `d` など)を、単語単位で辞書照合しながら補正する。`symspell` ベースの近傍検索を使い、補正後の語が辞書にあり、かつ補正前が辞書にない場合のみ適用する。固有名詞や専門用語の誤補正を避けるため、初版では信頼度の高い置換のみを有効化する。

#### 7.5.4 スマートクォート変換

ASCII クォート `"`, `'` を文脈に応じて `"`, `"`, `'`, `'` に変換する。語頭の `'` は左、語末の `'` は右、それ以外は前後の文字種で判定する。

#### 7.5.5 ページまたぎ判定

段落の最終文字がピリオド類でない場合、`Element::Paragraph::ends_mid_sentence` を `true` に設定する。Stage 3 で次ページ先頭段落との結合判定に使う。

## 8. Stage 3: EPUB 生成

### 8.1 入出力

- **入力**: `extracted.json` + `figures/`
- **出力**: 完成した EPUB ファイル

### 8.2 処理フロー

1. ExtractedDocument を読み込む
2. ページ境界を越えて Element 列を平坦化する
3. ページまたぎ段落を結合する(`ends_mid_sentence` を見て)
4. `Heading { level_hint: 1 }` の出現で章を切る
5. 各章を XHTML に変換する
6. メタデータ、目次、マニフェストを生成する
7. EPUB 3.2 形式で zip 化する

### 8.3 ページまたぎ段落結合

ページ N の最終 Element が `Paragraph { ends_mid_sentence: true }` で、ページ N+1 の最初の Element も `Paragraph` であって、かつ N+1 の段落が大文字で始まらない場合に、二つの段落を結合する。

ページ間に `Heading` や `Figure` が挟まる場合は結合しない。

### 8.4 章分割

`Heading { level_hint: 1 }` を章境界とする。書籍の冒頭(序文・前付け)が見出しなしで始まる場合に備え、最初の `Heading` が現れるまでの内容は "Front Matter" 章として扱う。

`level_hint: 2, 3` は章内見出しとして扱う。

### 8.5 XHTML マッピング

| Element | XHTML |
|---------|-------|
| `Heading { level: 1 }` | `<h1>{text}</h1>` |
| `Heading { level: 2 }` | `<h2>{text}</h2>` |
| `Heading { level: 3 }` | `<h3>{text}</h3>` |
| `Paragraph` | `<p>{text}</p>` |
| `Figure` (caption あり) | `<figure><img src="..." alt="..."/><figcaption>{caption}</figcaption></figure>` |
| `Figure` (caption なし) | `<figure><img src="..." alt=""/></figure>` |
| `Footnote` | `<aside epub:type="footnote" id="fn-{n}"><p>{text}</p></aside>` + 本文側に `<a epub:type="noteref" href="#fn-{n}">{marker}</a>` |

CSS は最小限に留める。本文フォントサイズや行間は EPUB リーダー側の設定に委ね、ツール側は構造のみ提供する。

### 8.6 EPUB パッケージング

EPUB 3.2 仕様に従い、以下のファイルを含む zip を作成する。

```
output.epub
├── mimetype                       (非圧縮、先頭)
├── META-INF/
│   └── container.xml
└── EPUB/
    ├── package.opf                (マニフェスト + spine)
    ├── nav.xhtml                  (目次、EPUB 3 の navigation document)
    ├── content/
    │   ├── ch01.xhtml
    │   ├── ch02.xhtml
    │   └── ...
    ├── images/
    │   └── ...
    └── styles/
        └── main.css
```

実装は `epub-builder` クレートを使用するか、依存を最小化したい場合は `zip` クレートで直接組む。後者はおよそ 200 行程度で書ける。

### 8.7 メタデータ

`SourceMetadata` から推定可能なものは推定し、不足分は CLI 引数または別途の `metadata.toml` から補う。

- `dc:title`: 表紙ページの最大フォント要素から推定。CLI で上書き可能
- `dc:creator`: 推定不能なため CLI または TOML 必須
- `dc:language`: 既定 `en`
- `dc:identifier`: UUID v4 を自動生成
- `dc:date`: 生成時刻

## 9. クレート構成

Cargo workspace 構成とする。

```
bindery/
├── Cargo.toml                     # [workspace]
├── crates/
│   ├── bindery-ir/               # IR 型定義(全段共有)
│   ├── bindery-layout/           # Stage 1
│   ├── bindery-extract/          # Stage 2
│   ├── bindery-epub/             # Stage 3
│   └── bindery-cli/              # CLI フロントエンド
├── tests/
│   └── fixtures/                  # 小サンプル PDF
└── docs/
    └── design.md                  # 本書
```

### 9.1 bindery-ir

全 IR 型(`LayoutDocument`, `ExtractedDocument` 他)、共通エラー型、座標系のユーティリティを提供する。`serde`, `serde_json` 以外の依存を持たない純粋なデータ層。

### 9.2 bindery-layout

`LayoutAnalyzer` トレイトと `TesseractLayoutAnalyzer` 実装。`pdfium-render` による PDF ラスタライズと埋め込み画像抽出。ヘッダー・フッター検出、読み順計算。

主要依存: `pdfium-render`, `image`, `imageproc`, `bindery-ir`。

### 9.3 bindery-extract

`OcrEngine` トレイトと `TesseractOcrEngine` 実装。テキスト後処理(ハイフネーション、スマートクォート、誤認識補正)。図版切り出し。

主要依存: `image`, `symspell`, 英語辞書、`bindery-ir`。Tesseract はサブプロセス実行を既定とし、C バインディング(`tesseract-rs`)は将来オプション化する。

### 9.4 bindery-epub

ExtractedDocument から EPUB 3 への変換。XHTML テンプレート、目次生成、zip パッケージング。

主要依存: `epub-builder` または `zip` + `quick-xml`、`bindery-ir`。

### 9.5 bindery-cli

`clap` ベースの CLI。各 Stage を個別実行するサブコマンドと、全段通しのサブコマンドを提供する。設定ファイル(TOML)読み込みもここに置く。

主要依存: `clap`, `tracing`, `tracing-subscriber`, 上記 4 クレート。

## 10. CLI 設計

### 10.1 サブコマンド

```
bindery layout  <pdf>             --out <dir>      [--dpi 300]
bindery extract <layout-dir>      --out <dir>      [--ocr tesseract]
bindery epub    <extracted-dir>   --out <epub>     [--meta meta.toml]
bindery all     <pdf>             --out <epub>     [--meta meta.toml]
bindery overlay <layout-dir>      --out <dir>      # デバッグ可視化
```

### 10.2 設定ファイル(metadata.toml)

```toml
[book]
title  = "Example Book"
author = "Jane Doe"
language = "en"
publisher = "..."
publication_date = "1925"

[processing]
dpi = 300
layout_analyzer = "tesseract"   # or "onnx"
ocr_engine = "tesseract"
hyphenation_strategy = "dictionary"
```

### 10.3 終了コード

| コード | 意味 |
|--------|------|
| 0 | 成功 |
| 1 | 入力エラー(ファイル不在、不正な PDF) |
| 2 | 処理エラー(OCR エンジン起動失敗など) |
| 3 | 部分的失敗(警告を伴う完了。EPUB は生成されている) |

## 11. エラー処理とロギング

### 11.1 エラー分類

`thiserror` で定義した `BookToolError` をクレート横断で使う。エラーは以下に大別する。

- `Io`: ファイル I/O。回復不能、即終了
- `Parse`: PDF や IR JSON のパース失敗。回復不能
- `Ocr`: OCR エンジンのエラー。Region 単位で握りつぶし、警告ログを残して処理継続
- `Layout`: レイアウト解析の異常。Region 単位で `Unknown` にフォールバック

### 11.2 ロギング

`tracing` を採用する。各 Stage 開始時に span を開き、ページ単位、Region 単位で構造化ログを出す。

ログレベル方針:

- `ERROR`: 処理中断を伴う失敗
- `WARN`: 部分的失敗(該当 Region をスキップ)、低信頼度判定
- `INFO`: ページ完了、Stage 完了
- `DEBUG`: Region 単位の判定詳細
- `TRACE`: OCR 結果の生テキスト

### 11.3 デバッグ可視化

`bindery overlay` サブコマンドで、`layout.json` とページ画像から、Region をタイプ別の色で塗ったオーバーレイ PNG を生成する。開発・デバッグ・将来の手動補正 UI の基礎となる。

## 12. テスト戦略

### 12.1 単体テスト

各クレート内に `#[cfg(test)]` で配置。特に注力する箇所:

- `bindery-ir`: JSON ラウンドトリップの保全
- `bindery-layout`: 読み順計算のエッジケース(2 段組、図版混入)、ヘッダー・フッター検出
- `bindery-extract`: ハイフネーション解消、スマートクォート変換、誤認識補正
- `bindery-epub`: ページまたぎ段落結合、章分割

### 12.2 結合テスト

`tests/fixtures/` に小規模サンプル PDF(2〜10 ページ)を複数配置し、全段を通して EPUB を生成し、出力を期待値と比較する。

サンプルは以下を含める。

- 単段組プレーンテキスト
- 2 段組
- 図版+キャプション
- 章境界をまたぐ段落
- ヘッダー・フッターあり

### 12.3 EPUB 検証

`epubcheck` をテストパイプラインに組み込み、生成された EPUB が EPUB 3.2 仕様に準拠することを CI で検証する。

### 12.4 回帰テスト

実書籍(著作権切れの Project Gutenberg 由来 PDF など)を用いた end-to-end 回帰テストを別ディレクトリに配置し、出力 EPUB のハッシュを記録する。OCR の非決定性によるノイズを許容するため、単純なバイナリ比較ではなく、構造(章数、段落数、図版数)の比較とする。

## 13. 開発ロードマップ

### Phase 0: 基盤(0.5 週)

- ワークスペース初期化
- `bindery-ir` の型定義
- `tracing` セットアップ
- `xtask` 的なビルドスクリプトおよび CI

### Phase 1: 貫通(1.5 週)

ゴール: 何らかの EPUB が生成されるパイプライン全段を通す。

- Stage 1: pdfium でページ画像化、Tesseract hOCR で領域抽出。タグは全部 `Paragraph`、`Heading` 検出はフォントサイズ閾値の素朴版
- Stage 2: 領域単位 OCR、ハイフネーション解消の最小版
- Stage 3: 章なし(全文 1 章)、段落のみの EPUB 生成
- `bindery overlay` の最小版

この時点で「読める EPUB」が出る。品質は問わない。

### Phase 2: 構造化品質(2 週)

- ヘッダー・フッター・ページ番号の全ページ横断検出
- 見出し検出の改善(フォントサイズ分布クラスタリング)
- 章分割
- 図版抽出とキャプション紐付け
- 2 段組の読み順
- ページまたぎ段落結合

### Phase 3: テキスト品質(1 週)

- 辞書ベースのハイフネーション判定
- スマートクォート変換
- OCR 誤認識補正
- 脚注検出と EPUB 上のリンク化

### Phase 4: 運用機能(1 週)

- メタデータ TOML
- `epubcheck` 統合
- 設定ファイル全般
- ドキュメント整備

### Phase 5: GUI 化(別フェーズ)

Tauri v2 で GUI を被せる。`bindery-cli` のサブコマンド呼び出しに加え、`overlay` 結果を表示してユーザが Region のタグを修正できる UI を提供する。修正は新たな `LayoutAnalyzer` 実装(`ManualLayoutAnalyzer`)として表現する。

## 14. 将来拡張

### 14.1 ONNX レイアウトモデル

PubLayNet または DocLayNet で学習されたモデルを `ort` 経由で実行し、`OnnxLayoutAnalyzer` として組み込む。Tesseract ベース実装より高い分類精度が期待される。モデルは初回起動時に Hugging Face からダウンロードしてキャッシュする。

### 14.2 クラウド OCR

Google Cloud Vision Document Text Detection、Azure Document Intelligence を `OcrEngine` 実装として追加。ローカル処理を既定としつつ、品質要求が高い書籍のためのオプションとする。

### 14.3 LLM ビジョン後処理

Claude / GPT-4o / Gemini のビジョン API を用いて、ページ画像と OCR 結果の両方を渡し、構造化を任せる経路を Stage 1.5 として追加可能。特に章タイトル抽出、図版キャプション紐付けの精度向上に効くと予想される。コストとのトレードオフで選択式とする。

### 14.4 表構造化

`Region::Table` の OCR 結果を構造化 HTML テーブルに変換する。`unstructured` 系のテーブル抽出ライブラリ、または専用の Table Recognition モデル(TabNet、TableTransformer)を使う。

### 14.5 縦書き・CJK 対応

`Language` enum と `WritingMode` を IR に追加することで、設計上は受け入れ可能な構造になっている。実装時に必要なのは、Tesseract `jpn_vert` の組み込み、ルビ抽出、`writing-mode: vertical-rl` を出力 CSS に切り替える分岐の追加。

### 14.6 部分的手動補正のワークフロー

Stage 1 出力の `layout.json` を GUI で編集 → Stage 2 から再実行、という反復ワークフローを公式にサポートする。これは Phase 5 の GUI と一体で設計する。

---

## 改訂履歴

| バージョン | 日付       | 変更内容 |
|-----------|-----------|----------|
| 0.1       | 2026-05-10 | 初版(プロジェクト名 booktool 仮置き) |
| 0.2       | 2026-05-10 | プロジェクト名を Bindery に確定。クレート名を bindery-* に変更 |
