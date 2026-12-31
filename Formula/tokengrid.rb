# brew tap dshakes/tokengrid https://github.com/dshakes/tokengrid && brew trust --formula dshakes/tokengrid/tokengrid && brew install tokengrid
class Tokengrid < Formula
  desc "Finds idle GPU-hours in an LLM inference fleet and gets them back"
  homepage "https://dshakes.github.io/tokengrid/"
  # ponytail: builds from source at the tag, so no per-platform checksums to keep in step
  # with each release. Switch to the release tarballs if build time becomes a complaint.
  url "https://github.com/dshakes/tokengrid.git", tag: "v0.0.4"
  license "Apache-2.0"
  head "https://github.com/dshakes/tokengrid.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/tokengrid")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/tokengrid --version")
  end
end
