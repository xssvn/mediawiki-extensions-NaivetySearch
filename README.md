# NaivetySearch

**NaivetySearch** is a fast and lightweight MediaWiki extension that provides enhanced searching capabilities for your wiki. The extension and its daemon are designed to be a slimmer, more efficient alternative to CirrusSearch, providing functionality your readers appreciate while keeping the background footprint minimal - something _your server_ will appreciate, too!

## Daemon

### Through `.deb`

```sh
curl -fL -o naivety-searchd.deb "https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases/latest/download/naivety-searchd-$(dpkg --print-architecture).deb"
sudo apt install ./naivety-searchd.deb
```

### Through `.rpm`

```sh
curl -fL -o naivety-searchd.rpm "https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases/latest/download/naivety-searchd-$(uname -m).rpm"
sudo dnf install ./naivety-searchd.rpm
sudo systemctl enable --now naivety-searchd
```

### Through tarball

Download an archive from [releases](https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases), then install the binary and systemd unit:

```sh
curl -fsSL "https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases/latest/download/naivety-searchd-$(uname -m)-unknown-linux-gnu.tar.gz" | tar -xz
cd naivety-searchd-$(uname -m)-unknown-linux-gnu

sudo install -m755 naivety-searchd /usr/local/bin/
sudo install -m644 naivety-searchd.service /etc/systemd/system/
sudo systemctl enable --now naivety-searchd
```

Do note that the unit runs as `www-data` and will create `/var/lib/naivety-search` automatically. If you'd like to run as a different user, use `sudo systemctl edit naivety-searchd` to set `User=` and `Group=`.

## Extension

### Using [phuo](https://github.com/t7ru/phuo)

```sh
phuo add github:xssvn/NaivetySearch
```

In `LocalSettings.php`:

```php
$wgSearchType = 'NaivetySearch';
```

Build the index:

```sh
phuo run NaivetySearch:ForceSearchIndex
```

### Traditional

```sh
git clone https://github.com/xssvn/mediawiki-extensions-NaivetySearch.git extensions/NaivetySearch
```

In `LocalSettings.php`:

```php
wfLoadExtension( 'NaivetySearch' );
$wgSearchType = 'NaivetySearch';
```

Build the index:

```sh
php maintenance/run.php NaivetySearch:ForceSearchIndex
```

## License

[MIT](./LICENSE)
