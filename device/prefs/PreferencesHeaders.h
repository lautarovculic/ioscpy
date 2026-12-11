// Minimal declarations for the private Preferences.framework classes a settings
// bundle needs.
//
// iOS ships no headers for Preferences.framework (the SDK only has a .tbd), so
// nothing here can be imported. Only the handful of selectors this bundle actually
// calls are declared, which keeps the surface small.

#import <UIKit/UIKit.h>

// A single row. `identifier` is how we recognise our own rows again.
@interface PSSpecifier : NSObject
+ (instancetype)preferenceSpecifierNamed:(NSString *)name
                                  target:(id)target
                                    set:(SEL)setter
                                    get:(SEL)getter
                                 detail:(Class)detail
                                   cell:(NSInteger)cell
                                   edit:(Class)edit;
+ (instancetype)groupSpecifierWithName:(NSString *)name;
@property (nonatomic, copy) NSString *identifier;
@property (nonatomic, strong) NSMutableDictionary *properties;
@property (nonatomic, copy) NSString *name;
- (void)setProperty:(id)value forKey:(NSString *)key;
- (id)propertyForKey:(NSString *)key;
@end

// Cell styles, as Preferences.framework numbers them. These have to be exact:
// a wrong value doesn't fail to build, it silently renders the wrong kind of row
// (a title/value row asked for as 0 becomes a section header, for instance).
// The canonical PSCellType values. Getting one wrong doesn't fail to build, it
// silently renders a different kind of row, so they are spelled out with their
// framework names.
enum {
    IOSPYCellGroup = 0,       // PSGroupCell
    IOSPYCellLink = 1,        // PSLinkCell (disclosure chevron)
    IOSPYCellTitleValue = 4,  // PSTitleValueCell (title left, value right, no chevron)
    IOSPYCellSwitch = 6,      // PSSwitchCell
    IOSPYCellButton = 13,     // PSButtonCell
};

@interface PSListController : UIViewController <UITableViewDataSource, UITableViewDelegate> {
    // Declared because the subclass reads it: Preferences.framework keeps the
    // built specifier list here and every subclass caches into it.
    NSArray *_specifiers;
}
- (NSArray *)specifiers;
- (void)setSpecifiers:(NSArray *)specifiers;
- (void)reloadSpecifiers;
- (void)reloadSpecifier:(PSSpecifier *)specifier;
- (PSSpecifier *)specifierForID:(NSString *)identifier;
// Used to recognise which row was tapped. PSListController is a
// UITableViewController, so row selection is the one dispatch path that is always
// there, unlike a button cell's own action plumbing.
- (PSSpecifier *)specifierAtIndexPath:(NSIndexPath *)indexPath;
@end
