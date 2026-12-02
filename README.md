# NaivetySearch

**NaivetySearch** is a fast and lightweight MediaWiki extension that provides enhanced searching capabilities for your wiki. The extension and its daemon are designed to be a slimmer, more efficient alternative to CirrusSearch, providing functionality your readers appreciate while keeping the background footprint minimal - something _your server_ will appreciate, too!

## Daemon

Get a binary from [releases](https://github.com/xssvn/mediawiki-extensions-NaivetySearch/releases).

Then install it and its systemd service:

```sh
mkdir -p /var/lib/naivety-search
chown www-data:www-data /var/lib/naivety-search # or whatever your web server user is
install -m755 naivety-searchd /usr/local/bin/
install -m644 daemon/naivety-searchd.service /etc/systemd/system/
systemctl enable --now naivety-searchd
```

## Extension

Clone this repo into your extensions directory:

```sh
git clone https://github.com/xssvn/mediawiki-extensions-NaivetySearch.git extensions/NaivetySearch
```

Then load it in your `LocalSettings.php`:

```php
wfLoadExtension( 'NaivetySearch' );
$wgSearchType = 'NaivetySearch';
```

Finally, get the search index built:

```sh
php maintenance/run.php NaivetySearch:ForceSearchIndex
```
