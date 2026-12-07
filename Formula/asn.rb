class Asn < Formula
  desc "Your Asana Inbox in the terminal, with vim keys and a scriptable CLI"
  homepage "https://github.com/lplotni/asana-tui"
  version "0.5.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/lplotni/asana-tui/releases/download/v0.5.0/asn-v0.5.0-aarch64-apple-darwin.tar.gz"
      sha256 "d17be0d67fe1fa50a5f37ec6e0d471fa33eeb4434d9e21fd652aad6a5cfca84b"
    end
    on_intel do
      url "https://github.com/lplotni/asana-tui/releases/download/v0.5.0/asn-v0.5.0-x86_64-apple-darwin.tar.gz"
      sha256 "99fd6e6960cb5cf5453a5a6c1e8f8ee4d5ddef80ad30cde13c74da1458020888"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lplotni/asana-tui/releases/download/v0.5.0/asn-v0.5.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "7a9e7550404f58a1be779380c236637dbdb842580739e3bc22ca69d8026ad8ca"
    end
    on_intel do
      url "https://github.com/lplotni/asana-tui/releases/download/v0.5.0/asn-v0.5.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "101b0a11803a2a3da3af434f7d0d6efbc095fe07910d8d34afb35683a008f951"
    end
  end

  def install
    bin.install "asn"
  end

  test do
    assert_match "asn", shell_output("#{bin}/asn --version")
  end
end
