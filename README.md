# NaivetySearch

**NaivetySearch** is a fast and lightweight MediaWiki extension that provides enhanced searching capabilities for your wiki. The extension and its daemon are designed to be a slimmer, more efficient alternative to CirrusSearch, providing functionality your readers appreciate while keeping the background footprint minimal - something _your server_ will appreciate, too!

## Daemon

Download an archive from [releases](https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases), then install the binary and systemd unit:

```sh
curl -fsSL "https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases/latest/download/naivety-searchd-$(uname -m)-unknown-linux-gnu.tar.gz" | tar -xz
cd naivety-searchd-$(uname -m)-unknown-linux-gnu

mkdir -p /var/lib/naivety-search
chown www-data:www-data /var/lib/naivety-search # or whatever your web server user is
install -m755 naivety-searchd /usr/local/bin/
install -m644 naivety-searchd.service /etc/systemd/system/
systemctl enable --now naivety-searchd
```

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
